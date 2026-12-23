"""Tests for GitHubHost's two-phase collection: light list + parallel evidence enrichment.

The heavy ``statusCheckRollup`` field makes a single ``gh pr list`` 504 on a large open set (measured
at 60 PRs). GitHubHost therefore fetches the light metadata in one list call and enriches each PR's
checks and review evidence with bounded per-PR calls, degrading one failed enrichment to "no
checks/no authority" rather than aborting the whole plan. These tests pin that fail-closed seam.
"""

from __future__ import annotations

import json
from pathlib import Path
import sys
import subprocess
from collections.abc import Callable, Mapping, Sequence

import pytest

from pr_landing_planner import githubhost
from pr_landing_planner.gh_resolve import GhCommand
from pr_landing_planner.githubhost import GitHubHost, HostCommandError
from pr_landing_planner.landing_context import review_evidence_digest

@pytest.fixture(autouse=True)
def _fake_resolver(monkeypatch: pytest.MonkeyPatch) -> None:
    """Fake the resolver as well as ``_run``: ambient identity can't reach these tests.

    ``GitHubHost`` resolves gh lazily through the real ``resolve_gh()``, so a
    synthetic ``GH_PACED_ACCOUNT`` on a machine without gh-paced built used
    to fail most of this file with the plain-gh refusal. A fixed fake prefix
    makes the file hermetic by construction, whatever the farm exports.
    """
    monkeypatch.setattr(
        githubhost, "resolve_gh", lambda: GhCommand(["/fake/gh-fake"])
    )


_FakeRun = Callable[
    [Sequence[str], "str | None", tuple[int, ...], "Mapping[str, str] | None"],
    subprocess.CompletedProcess[str],
]


def _completed(stdout: str) -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(args=[], returncode=0, stdout=stdout, stderr="")


def _fake_run_factory(
    *,
    fail_view_for: frozenset[int] = frozenset(),
    missing_identity_for: frozenset[int] = frozenset(),
    missing_inline_identity_for: frozenset[int] = frozenset(),
    retired_inline_for: frozenset[int] = frozenset(),
    two_page_for: frozenset[int] = frozenset(),
    truncate_reviews_for: frozenset[int] = frozenset(),
    retirement_for: frozenset[int] = frozenset(),
    retirement_actor: str = "release-authority",
    retirement_role: str = "observer",
    retirement_event_author: str | None = "release-authority",
    permission: str = "write",
    permission_login: str = "release-authority",
    fail_permission: bool = False,
) -> _FakeRun:
    """Build a fake ``_run`` that answers the light list and each per-PR ``gh pr view``."""

    def fake_run(
        cmd: Sequence[str], cwd: str | None, allowed: tuple[int, ...] = (0,),
        env: Mapping[str, str] | None = None
    ) -> subprocess.CompletedProcess[str]:
        parts = list(cmd)
        if "list" in parts:
            fields = ",".join(parts)
            assert "statusCheckRollup" not in fields, "light list must omit rollup"
            assert "reviews" not in fields and "comments" not in fields
            return _completed(
                json.dumps(
                    [
                        {"number": 1, "headRefName": "a", "baseRefName": "main"},
                        {"number": 2, "headRefName": "b", "baseRefName": "main"},
                    ]
                )
            )
        if "view" in parts:
            number = int(parts[parts.index("view") + 1])
            if number in fail_view_for:
                raise HostCommandError(cmd, 1, "boom")
            rollup = [{"__typename": "CheckRun", "name": "ci", "status": "COMPLETED",
                       "conclusion": "SUCCESS"}]
            return _completed(
                json.dumps(
                    {
                        "number": number,
                        "headRefOid": "a" * 40,
                        "reviewDecision": "CHANGES_REQUESTED",
                        "statusCheckRollup": rollup,
                    }
                )
            )
        if "graphql" in parts:
            assert "--paginate" in parts and "--slurp" in parts
            number = int(next(part.split("=", 1)[1] for part in parts if part.startswith("number=")))
            query = next(part.split("=", 1)[1] for part in parts if part.startswith("query="))
            is_reviews = "reviews(first:" in query
            connection = "reviews" if is_reviews else "comments"
            if is_reviews:
                assert "submittedAt" in query
                assert "updatedAt" in query
                assert "lastEditedAt" in query
                node: dict[str, object] = {
                    "id": "" if number in missing_identity_for else f"review-{number}",
                    "author": {"login": "reviewer"},
                    "state": "CHANGES_REQUESTED",
                    "commit": {"oid": "a" * 40},
                    "submittedAt": "2026-09-04T12:00:00Z",
                    "updatedAt": "2026-09-04T12:00:00Z",
                    "lastEditedAt": None,
                    "body": "review body",
                }
            else:
                assert "createdAt" in query and "updatedAt" in query
                body = "resolution"
                if number in retirement_for:
                    body = (
                        f"[team, {retirement_actor}, session, model, role={retirement_role}]\n"
                        f"CHANGES-REQUESTED-WITHDRAWN-AT: codex {'a' * 40} "
                        f"BY {retirement_actor}\n"
                        "RETIRES 123456"
                    )
                event_author = (
                    retirement_event_author
                    if number in retirement_for
                    else "release-authority"
                )
                node = {
                    "id": f"comment-{number}",
                    "author": (
                        {"login": event_author} if event_author is not None else None
                    ),
                    "body": body,
                    "createdAt": "2026-09-04T12:00:00Z",
                    "updatedAt": "2026-09-04T12:00:00Z",
                    "isMinimized": False,
                    "minimizedReason": None,
                }
            pages = [
                {
                    "data": {"repository": {"pullRequest": {
                        "headRefOid": "a" * 40,
                        connection: {
                            "nodes": [node],
                            "pageInfo": {
                                "hasNextPage": number in two_page_for,
                                "endCursor": "cursor-1" if number in two_page_for else None,
                            },
                        },
                    }}}
                }
            ]
            if number in two_page_for and not (
                is_reviews and number in truncate_reviews_for
            ):
                second = dict(node)
                second["id"] = f"{node['id']}-page-2"
                pages.append(
                    {
                        "data": {"repository": {"pullRequest": {
                            "headRefOid": "a" * 40,
                            connection: {
                                "nodes": [second],
                                "pageInfo": {
                                    "hasNextPage": False,
                                    "endCursor": None,
                                },
                            },
                        }}}
                    }
                )
            return _completed(json.dumps(pages))
        if "api" in parts and "/collaborators/" in parts[-1]:
            assert "--paginate" not in parts and "--slurp" not in parts
            assert retirement_event_author is not None
            assert parts[-1].endswith(
                f"/collaborators/{retirement_event_author}/permission"
            )
            if fail_permission:
                raise HostCommandError(cmd, 1, "permission unavailable")
            return _completed(
                json.dumps(
                    {
                        "permission": permission,
                        "role_name": permission,
                        "user": {"login": permission_login},
                    }
                )
            )
        if "api" in parts:
            assert "--paginate" in parts and "--slurp" in parts
            endpoint = parts[-1]
            number = int(endpoint.split("/pulls/", 1)[1].split("/", 1)[0])
            position = None if number in retired_inline_for else 7
            identity: int | None = (
                None if number in missing_inline_identity_for else 1000 + number
            )
            return _completed(
                json.dumps(
                    [[
                        {
                            "id": identity,
                            "user": {"login": "reviewer"},
                            "pull_request_review_id": 500 + number,
                            "in_reply_to_id": None,
                            "body": "inline objection",
                            "path": "src/lib.rs",
                            "position": position,
                            "original_position": 7,
                            "line": position,
                            "original_line": 7,
                            "original_start_line": None,
                            "side": "RIGHT",
                            "start_line": None,
                            "start_side": None,
                            "subject_type": "line",
                            "commit_id": None,
                            "original_commit_id": "a" * 40,
                            "created_at": "2026-09-04T12:00:00Z",
                            "updated_at": "2026-09-04T12:00:00Z",
                        }
                    ]]
                )
            )
        raise AssertionError(f"unexpected command: {parts}")

    return fake_run


def test_list_open_prs_enriches_rollup_per_pr(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(githubhost, "_run", _fake_run_factory())
    prs = GitHubHost().list_open_prs("owner/repo", "main")
    assert [p.number for p in prs] == [1, 2]  # order follows the light list, not completion order
    assert all(len(p.checks) == 1 for p in prs)  # every PR got its rollup
    assert all(p.review_snapshot is not None for p in prs)
    assert all(not p.review_evidence_unavailable for p in prs)
    snapshot = prs[0].review_snapshot
    assert snapshot is not None
    assert {event.kind for event in snapshot.events} == {
        "review",
        "issue-comment",
        "review-comment",
    }
    assert all(event.head_sha == "" for event in snapshot.events if event.kind != "review")
@pytest.mark.parametrize(
    ("stdout", "message"),
    (
        ("", "empty stdout"),
        (json.dumps([{"number": 1}, "not-an-object"]), "entry 1 is not an object"),
        (
            json.dumps([{"number": number} for number in range(500)]),
            "500-item limit",
        ),
    ),
)
def test_live_list_refuses_when_pr_availability_is_unknown(
    monkeypatch: pytest.MonkeyPatch, stdout: str, message: str
) -> None:
    def list_only(
        cmd: Sequence[str], cwd: str | None, allowed: tuple[int, ...] = (0,),
        env: Mapping[str, str] | None = None
    ) -> subprocess.CompletedProcess[str]:
        assert "list" in cmd
        return _completed(stdout)

    monkeypatch.setattr(githubhost, "_run", list_only)
    with pytest.raises(ValueError, match=message):
        GitHubHost().list_open_prs("owner/repo", "main")


def test_live_list_accepts_an_explicit_empty_array(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(githubhost, "_run", lambda *_args, **_kwargs: _completed("[]"))
    assert GitHubHost().list_open_prs("owner/repo", "main") == ()




def test_native_reviews_and_issue_comments_include_every_paginated_page(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        githubhost, "_run", _fake_run_factory(two_page_for=frozenset({1}))
    )
    snapshot = GitHubHost().list_open_prs("owner/repo", "main")[0].review_snapshot
    assert snapshot is not None
    assert [event.kind for event in snapshot.events].count("review") == 2
    assert [event.kind for event in snapshot.events].count("issue-comment") == 2


def test_graphql_partial_data_with_errors_fails_closed() -> None:
    raw = [
        {
            "errors": [{"message": "review evidence is incomplete"}],
            "data": {
                "repository": {
                    "pullRequest": {
                        "headRefOid": "a" * 40,
                        "reviews": {
                            "nodes": [],
                            "pageInfo": {"hasNextPage": False, "endCursor": None},
                        },
                    }
                }
            },
        }
    ]
    with pytest.raises(ValueError, match="contains GraphQL errors"):
        githubhost._graphql_connection_from_slurp(
            raw, number=1, connection="reviews"
        )


def test_incomplete_native_review_pagination_fails_closed(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(
        githubhost,
        "_run",
        _fake_run_factory(
            two_page_for=frozenset({2}), truncate_reviews_for=frozenset({2})
        ),
    )
    prs = GitHubHost().list_open_prs("owner/repo", "main")
    by = {pr.number: pr for pr in prs}
    assert by[1].review_snapshot is not None
    assert by[2].review_snapshot is None
    assert by[2].review_evidence_unavailable
    assert by[2].checks == ()
    assert "#2" in capsys.readouterr().err


def test_list_open_prs_degrades_failed_rollup(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(githubhost, "_run", _fake_run_factory(fail_view_for=frozenset({2})))
    prs = GitHubHost().list_open_prs("owner/repo", "main")
    by = {p.number: p for p in prs}
    assert len(by[1].checks) == 1  # healthy PR still enriched
    assert by[2].checks == ()  # failed rollup degrades to no checks, PR is NOT dropped
    assert by[2].review_evidence_unavailable
    err = capsys.readouterr().err
    assert "#2" in err and "evidence enrichment failed" in err  # LOUD note, not silent


def test_missing_stable_review_identity_fails_closed(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(
        githubhost, "_run", _fake_run_factory(missing_identity_for=frozenset({2}))
    )
    prs = GitHubHost().list_open_prs("owner/repo", "main")
    by = {pr.number: pr for pr in prs}
    assert by[1].review_snapshot is not None
    assert by[2].review_snapshot is None
    assert by[2].review_evidence_unavailable
    assert by[2].checks == ()
    assert "#2" in capsys.readouterr().err


def test_missing_stable_inline_identity_fails_closed(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(
        githubhost,
        "_run",
        _fake_run_factory(missing_inline_identity_for=frozenset({2})),
    )
    prs = GitHubHost().list_open_prs("owner/repo", "main")
    by = {pr.number: pr for pr in prs}
    assert by[1].review_snapshot is not None
    assert by[2].review_snapshot is None
    assert by[2].review_evidence_unavailable
    assert by[2].checks == ()
    assert "#2" in capsys.readouterr().err


def test_same_timestamp_inline_retirement_changes_production_digest(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(githubhost, "_run", _fake_run_factory())
    active = GitHubHost().list_open_prs("owner/repo", "main")[0].review_snapshot
    assert active is not None

    monkeypatch.setattr(
        githubhost,
        "_run",
        _fake_run_factory(retired_inline_for=frozenset({1})),
    )
    retired = GitHubHost().list_open_prs("owner/repo", "main")[0].review_snapshot
    assert retired is not None

    assert {event.updated_at for event in active.events} == {
        "2026-09-04T12:00:00Z"
    }
    assert {event.updated_at for event in retired.events} == {
        "2026-09-04T12:00:00Z"
    }
    assert review_evidence_digest(active) != review_evidence_digest(retired)


@pytest.mark.parametrize("permission", ["triage", "write", "maintain", "admin"])
def test_exact_retirement_binds_current_actor_permission(
    monkeypatch: pytest.MonkeyPatch, permission: str
) -> None:
    monkeypatch.setattr(
        githubhost,
        "_run",
        _fake_run_factory(retirement_for=frozenset({1}), permission=permission),
    )
    snapshot = GitHubHost().list_open_prs("owner/repo", "main")[0].review_snapshot
    assert snapshot is not None
    retirement = next(event for event in snapshot.events if "RETIRES" in event.body)
    assert retirement.author == "release-authority"
    assert retirement.retirement_actor_permission == permission


def test_retirement_permission_change_changes_production_digest(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(
        githubhost,
        "_run",
        _fake_run_factory(retirement_for=frozenset({1}), permission="write"),
    )
    write = GitHubHost().list_open_prs("owner/repo", "main")[0].review_snapshot
    assert write is not None
    monkeypatch.setattr(
        githubhost,
        "_run",
        _fake_run_factory(retirement_for=frozenset({1}), permission="maintain"),
    )
    maintain = GitHubHost().list_open_prs("owner/repo", "main")[0].review_snapshot
    assert maintain is not None
    assert review_evidence_digest(write) != review_evidence_digest(maintain)


def test_repository_triage_role_is_authority_despite_read_base_permission() -> None:
    assert githubhost._repository_permission(
        {
            "permission": "read",
            "role_name": "triage",
            "user": {"login": "release-authority"},
        },
        "release-authority",
    ) == "triage"


@pytest.mark.parametrize(
    (
        "permission",
        "permission_login",
        "fail_permission",
        "retirement_actor",
        "retirement_event_author",
        "expected_permission_calls",
        "expected_permission",
        "expected_note",
    ),
    [
        ("", "release-authority", False, "release-authority", "release-authority", 1, "", True),
        ("read", "release-authority", False, "release-authority", "release-authority", 1, "", True),
        ("write", "different-actor", False, "release-authority", "release-authority", 1, "", True),
        ("write", "release-authority", True, "release-authority", "release-authority", 1, "", True),
        ("write", "release-authority", False, "different-actor", "release-authority", 1, "write", False),
        ("write", "host-a", False, "departed", "host-a", 1, "write", False),
        ("write", "release-authority", False, "departed", None, 0, "", False),
    ],
)
def test_unavailable_retirement_permission_keeps_snapshot_without_authority(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
    permission: str,
    permission_login: str,
    fail_permission: bool,
    retirement_actor: str,
    retirement_event_author: str | None,
    expected_permission_calls: int,
    expected_permission: str,
    expected_note: bool,
) -> None:
    permission_calls = 0
    fake_run = _fake_run_factory(
        retirement_for=frozenset({2}),
        permission=permission,
        permission_login=permission_login,
        fail_permission=fail_permission,
        retirement_actor=retirement_actor,
        retirement_event_author=retirement_event_author,
        retirement_role="reviewer",
    )

    def counting_run(
        cmd: Sequence[str], cwd: str | None, allowed: tuple[int, ...] = (0,),
        env: Mapping[str, str] | None = None
    ) -> subprocess.CompletedProcess[str]:
        nonlocal permission_calls
        if "/collaborators/" in cmd[-1]:
            permission_calls += 1
        return fake_run(cmd, cwd, allowed, env)

    monkeypatch.setattr(githubhost, "_run", counting_run)
    prs = GitHubHost().list_open_prs("owner/repo", "main")
    by_number = {pr.number: pr for pr in prs}
    assert by_number[1].review_snapshot is not None
    snapshot = by_number[2].review_snapshot
    assert snapshot is not None
    assert len(snapshot.events) == 3
    retirement = next(event for event in snapshot.events if "RETIRES" in event.body)
    assert retirement.author == (retirement_event_author or "")
    assert retirement.retirement_actor_permission == expected_permission
    assert by_number[2].checks
    assert permission_calls == expected_permission_calls
    has_note = "retirement permission unavailable" in capsys.readouterr().err
    assert has_note is expected_note


def test_production_snapshot_rejects_missing_authority_fields() -> None:
    head = "a" * 40
    view = {"headRefOid": head, "reviewDecision": "CHANGES_REQUESTED"}
    review = {
        "id": "review-1",
        "author": {"login": "reviewer"},
        "state": "CHANGES_REQUESTED",
        "commit": {"oid": head},
        "submittedAt": "2026-09-04T12:00:00Z",
        "updatedAt": "2026-09-04T12:00:01Z",
        "lastEditedAt": None,
        "body": "review body",
    }
    issue = {
        "id": "comment-1",
        "author": {"login": "release-authority"},
        "body": "resolution",
        "createdAt": "2026-09-04T12:00:00Z",
        "updatedAt": "2026-09-04T12:00:01Z",
        "isMinimized": False,
        "minimizedReason": None,
    }
    inline = {
        "id": 1001,
        "user": {"login": "reviewer"},
        "pull_request_review_id": 501,
        "in_reply_to_id": None,
        "body": "inline objection",
        "path": "src/lib.rs",
        "position": 7,
        "original_position": 7,
        "line": 7,
        "original_line": 7,
        "original_start_line": None,
        "side": "RIGHT",
        "start_line": None,
        "start_side": None,
        "subject_type": "line",
        "commit_id": None,
        "original_commit_id": head,
        "created_at": "2026-09-04T12:00:00Z",
        "updated_at": "2026-09-04T12:00:01Z",
    }
    missing_decision = dict(view)
    missing_decision.pop("reviewDecision")
    with pytest.raises(ValueError, match="reviewDecision"):
        githubhost._review_snapshot(missing_decision, [review], [issue], [inline])

    alien_review = dict(review)
    alien_review["state"] = "ALIEN_STATE"
    with pytest.raises(ValueError, match="unknown state"):
        githubhost._review_snapshot(view, [alien_review], [issue], [inline])
    for source, key in ((review, "updatedAt"), (issue, "createdAt"), (inline, "created_at")):
        malformed = dict(source)
        malformed.pop(key)
        with pytest.raises(ValueError, match="lacks"):
            githubhost._review_snapshot(
                view,
                [malformed] if source is review else [review],
                [malformed] if source is issue else [issue],
                [malformed] if source is inline else [inline],
            )

    anonymous_review = dict(review)
    anonymous_review["author"] = None
    snapshot = githubhost._review_snapshot(
        view, [anonymous_review], [issue], [inline]
    )
    assert snapshot.events[0].author == ""
    assert review_evidence_digest(snapshot)

def test_ambient_identity_cannot_reach_the_rollup_tests(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    # The resolver fake above, not a scrubbed environment, is what keeps a
    # configured account (with no gh-paced anywhere) out of this file.
    monkeypatch.setenv("GH_PACED_ACCOUNT", "synthetic-account")
    monkeypatch.setenv("GH_HOST", "tenant.example.invalid")
    monkeypatch.setenv("PATH", "")
    monkeypatch.setattr(githubhost, "_run", _fake_run_factory())
    assert [p.number for p in GitHubHost().list_open_prs("owner/repo", "main")] == [1, 2]


def test_an_empty_path_entry_cant_supply_git_gh_or_bash(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Both planners ran ./git (and Rust's ./gh) behind an empty entry,
    # while the resolver refused a bare name. Recorders in the working
    # directory prove nothing planted there runs.
    from pr_landing_planner.priority import CommandPriority

    ran = tmp_path / "ran"
    for name in ("git", "gh", "bash"):
        fake = tmp_path / name
        fake.write_text(f"#!{sys.executable}\nopen({str(ran)!r}, 'a').write({name!r})\n")
        fake.chmod(0o755)
    monkeypatch.chdir(tmp_path)
    for path in ("", ":", ":/no-such-dir"):
        monkeypatch.setenv("PATH", path)
        with pytest.raises(HostCommandError, match="nonempty PATH"):
            githubhost._run(["git", "rev-parse", "HEAD"], cwd=str(tmp_path))
        host = GitHubHost(git_dir=str(tmp_path), gh_cmd="gh")
        with pytest.raises(HostCommandError, match="nonempty PATH"):
            host._run_gh(["pr", "list"])
        source = CommandPriority("printf 1")
        assert source.priority(1, []) == source._default
        assert "nonempty PATH" in (source.last_error or "")
    assert not ran.exists()
    # A real entry beside the empty one still answers, by absolute path.
    tools = tmp_path / "tools"
    tools.mkdir()
    git = tools / "git"
    git.write_text(f"#!{sys.executable}\nprint('tools-git')\n")
    git.chmod(0o755)
    monkeypatch.setenv("PATH", f":{tools}")
    assert githubhost._run(["git"], cwd=str(tmp_path)).stdout.strip() == "tools-git"
    assert not ran.exists()


def _recording_fake(path: Path, record: Path, label: str, body: str = "") -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        f"#!{sys.executable}\nimport json, os, sys\n"
        f"open({str(record)!r}, 'a').write(json.dumps("
        f"[{label!r}, os.getcwd(), *sys.argv[1:]]) + '\\n')\n" + body
    )
    path.chmod(0o755)
    return path


def test_the_wrapper_wraps_networked_calls_and_local_git_keeps_its_subcommand(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # _net knows which calls it wrapped, so nothing downstream guesses
    # from the wrapper's length. The Rust edition guessed and looked for
    # `rev-parse` on PATH after every wrapped fetch; a rev-parse fake and
    # a program-shaped wrapper argument keep both editions honest here.
    record, stray = tmp_path / "record", tmp_path / "stray"
    tools, clone = tmp_path / "tools", tmp_path / "clone"
    clone.mkdir()
    _recording_fake(
        tools / "net", record, "net", "os.execv(sys.argv[2], sys.argv[2:])\n"
    )
    _recording_fake(
        tools / "git", record, "git",
        "print('a' * 40) if sys.argv[1] == 'rev-parse' else None\n",
    )
    _recording_fake(tools / "gh", record, "gh", "print('[]')\n")
    _recording_fake(tools / "rev-parse", stray, "rev-parse")
    _recording_fake(clone / "git", stray, "planted-git")
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", f":{tools}")
    host = GitHubHost(git_dir=str(clone.resolve()), net_wrapper=["net", "git"], gh_cmd="gh")

    assert host.prefetch_refs([("refs/heads/x", "refs/planner/x")]) == {
        "refs/planner/x": "a" * 40
    }
    assert host.merge_tree("left", "right") == ()
    assert host._run_gh(["pr", "list"]).stdout.strip() == "[]"

    calls = [json.loads(line) for line in record.read_text().splitlines()]
    # Git keeps the entry's own name and gh the canonical file it was judged as.
    git, gh = str(tools / "git"), str((tools / "gh").resolve())
    # The wrapper's own "git" argument stands verbatim in front of the
    # resolved program it wraps, for the fetch and for gh alike.
    assert calls[0] == ["net", str(clone.resolve()), "git", git, "fetch", "--quiet",
                        "--no-tags", "origin", "+refs/heads/x:refs/planner/x"]
    assert calls[1] == ["git", str(clone.resolve()), "fetch", "--quiet", "--no-tags",
                        "origin", "+refs/heads/x:refs/planner/x"]
    # Local git never met the wrapper, and its subcommands are words.
    assert calls[2] == ["git", str(clone.resolve()), "rev-parse", "refs/planner/x"]
    assert calls[3] == ["git", str(clone.resolve()), "merge-tree", "--write-tree",
                        "--name-only", "--messages", "left", "right"]
    assert calls[4] == ["net", str(tmp_path.resolve()), "git", gh, "pr", "list"]
    assert calls[5] == ["gh", str(tmp_path.resolve()), "pr", "list"]
    assert not stray.exists()


def test_relative_and_non_utf8_path_entries_name_one_program(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # A relative entry counts from this process's directory, not from the
    # clone the child runs in, so PATH=tools can't name one gh and a
    # different git inside the clone. The decoy inside the clone and the
    # replacement-character decoy are the two wrong files on offer.
    import os

    record, stray = tmp_path / "record", tmp_path / "stray"
    clone = tmp_path / "clone"
    _recording_fake(tmp_path / "tools" / "git", record, "tools-git",
                    "print('tools-git')\n")
    _recording_fake(clone / "tools" / "git", stray, "clone-git")
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", "tools")
    out = githubhost._run(["git", "rev-parse", "HEAD"], cwd=str(clone))
    assert out.stdout.strip() == "tools-git"
    assert json.loads(record.read_text()) == [
        "tools-git", str(clone.resolve()), "rev-parse", "HEAD"]
    assert not stray.exists()

    bad = tmp_path / os.fsdecode(b"bad-\xff")
    _recording_fake(bad / "git", record, "bad-git", "print('bad-git')\n")
    _recording_fake(tmp_path / "bad-\ufffd" / "git", stray, "decoy")
    monkeypatch.setenv("PATH", str(bad))
    assert githubhost._run(["git"], cwd=str(clone)).stdout.strip() == "bad-git"
    assert not stray.exists()


def test_priority_and_the_version_stamp_spawn_no_bare_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The rest of this planner's spawns: a wrapper and bash in front of
    # the priority shell command, and the git --version asks for a commit.
    # The shell command itself stays its author's, verbatim.
    from pr_landing_planner import cli
    from pr_landing_planner.priority import CommandPriority

    record, stray = tmp_path / "record", tmp_path / "stray"
    tools = tmp_path / "tools"
    _recording_fake(
        tools / "net", record, "net", "os.execv(sys.argv[2], sys.argv[2:])\n"
    )
    _recording_fake(tools / "bash", record, "bash", "print(7)\n")
    _recording_fake(
        tools / "git", record, "git",
        "print('b' * 40) if 'rev-parse' in sys.argv else None\n",
    )
    _recording_fake(tmp_path / "git", stray, "planted")
    _recording_fake(tmp_path / "bash", stray, "planted")
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", f":{tools}")
    source = CommandPriority("gh pr list {pr}", wrapper=["net", "bash"])
    assert source.priority(3, []) == 7
    calls = [json.loads(line) for line in record.read_text().splitlines()]
    assert calls[0] == ["net", str(tmp_path.resolve()), "bash",
                        str(tools / "bash"), "-c", "gh pr list 3"]
    assert calls[1] == ["bash", str(tmp_path.resolve()), "-c", "gh pr list 3"]

    monkeypatch.setattr(sys, "argv", ["planner", "--version"])
    monkeypatch.delenv("PLANNER_TEST_COMMIT", raising=False)
    assert cli._build_commit("PLANNER_TEST_COMMIT") == "b" * 40
    monkeypatch.setenv("PATH", ":/nope")
    assert cli._build_commit("PLANNER_TEST_COMMIT") == "unknown"
    source = CommandPriority("printf 1", wrapper=["net"])
    assert source.priority(3, []) == source._default
    assert "nonempty PATH" in (source.last_error or "")
    assert not stray.exists()


def test_the_planners_ordinary_spawns_keep_a_shims_name(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # Local git, git behind the network wrapper, the priority wrapper
    # and its shell, and the version stamp, all symlinked to one
    # dispatching binary. Bash is the seat where the name matters most
    # here, since a shell reads its own argv[0] to decide what it is.
    from pr_landing_planner import cli
    from pr_landing_planner.priority import CommandPriority

    record = tmp_path / "record"
    shim = tmp_path / "shimbin" / "mise-like"
    _recording_fake(
        shim, record, "shim",
        "name = os.path.basename(sys.argv[0])\n"
        f"open({str(record)!r}, 'a').write(json.dumps(['argv0', sys.argv[0]]) + '\\n')\n"
        "if name == 'net':\n    os.execv(sys.argv[1], sys.argv[1:])\n"
        "elif name == 'bash':\n    print(7)\n"
        "elif 'rev-parse' in sys.argv:\n    print('b' * 40)\n"
        "else:\n    print(name)\n",
    )
    tools, clone = tmp_path / "tools", tmp_path / "clone"
    tools.mkdir()
    clone.mkdir()
    for name in ("git", "bash", "net"):
        (tools / name).symlink_to(shim)
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", str(tools))

    assert githubhost._run(["git", "status"], cwd=str(clone)).stdout.strip() == "git"
    host = GitHubHost(git_dir=str(clone), net_wrapper=["net"])
    wrapped = host._net(["git", "fetch"])
    assert wrapped == ["net", str(tools / "git"), "fetch"]
    assert githubhost._run(wrapped, cwd=str(clone)).stdout.strip() == "git"
    assert CommandPriority("printf 7", wrapper=["net"]).priority(3, []) == 7
    monkeypatch.setattr(sys, "argv", ["planner", "--version"])
    monkeypatch.delenv("PLANNER_TEST_COMMIT", raising=False)
    assert cli._build_commit("PLANNER_TEST_COMMIT") == "b" * 40

    argv0 = [
        json.loads(line)[1]
        for line in record.read_text().splitlines()
        if json.loads(line)[0] == "argv0"
    ]
    assert argv0 == [
        str(tools / "git"),
        str(tools / "net"), str(tools / "git"),
        str(tools / "net"), str(tools / "bash"),
        str(tools / "git"), str(tools / "git"),
    ]


def test_a_gh_deleted_after_the_list_degrades_enrichment(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # The command resolves once and the host caches it, so a fake that
    # lists one pull request and then deletes itself used to raise a
    # bare FileNotFoundError enrichment never caught: a plan Rust
    # finished with the pull request held exited 2. Every spawn comes
    # through _run, and _run answers a spawn failure as the host
    # command error both degradations already catch.
    fake = tmp_path / "gh"
    fake.write_text(
        f"#!{sys.executable}\nimport json, os, sys\n"
        "print(json.dumps([{'number': 1, 'headRefName': 'a', 'baseRefName': 'main'}]))\n"
        "os.unlink(sys.argv[0])\n"
    )
    fake.chmod(0o755)
    host = GitHubHost(git_dir=str(tmp_path), gh_cmd=str(fake))
    prs = host.list_open_prs("owner/repo", "main")
    assert [p.number for p in prs] == [1]
    assert prs[0].review_evidence_unavailable
    assert prs[0].checks == ()
    assert "#1" in capsys.readouterr().err
    # The retirement seat meets the same error type, not an OSError,
    # and the binder above it turns that spawn failure into the
    # degradation itself: calling the seat alone wouldn't catch a
    # binder that stopped catching it, or that dropped the events.
    with pytest.raises(HostCommandError, match="could not run"):
        host._retirement_permission("owner/repo", "someone")
    from pr_landing_planner.model import ReviewEvidenceEvent, ReviewEvidenceSnapshot

    head = "a" * 40
    retirement = ReviewEvidenceEvent(
        kind="issue-comment",
        identity="comment-1",
        author="release-authority",
        state="ACTIVE",
        head_sha="",
        created_at="2026-09-04T12:00:00Z",
        updated_at="2026-09-04T12:00:00Z",
        body=(
            "[team, release-authority, session, model, role=observer]\n"
            f"CHANGES-REQUESTED-WITHDRAWN-AT: codex {head} "
            "BY release-authority\n"
            "RETIRES 123456"
        ),
    )
    review = ReviewEvidenceEvent(
        kind="review",
        identity="review-1",
        author="reviewer",
        state="CHANGES_REQUESTED",
        head_sha=head,
        created_at="2026-09-04T12:00:00Z",
        updated_at="2026-09-04T12:00:00Z",
        body="review body",
    )
    snapshot = ReviewEvidenceSnapshot(head, "CHANGES_REQUESTED", (review, retirement))
    bound = host._bind_retirement_permissions("owner/repo", snapshot)
    assert bound.events == (review, retirement)
    assert all(not event.retirement_actor_permission for event in bound.events)
    assert "retirement permission unavailable for release-authority" in capsys.readouterr().err
    # The rest of the spawn class: a file nobody can execute, a file
    # with no exec format Python will take, and a working directory
    # that went away.
    plain = tmp_path / "plain"
    plain.write_text("exit 0\n")
    plain.chmod(0o644)
    shebangless = tmp_path / "shebangless"
    shebangless.write_text("exit 0\n")
    shebangless.chmod(0o755)
    for cmd, cwd in (
        ([str(plain)], None),
        ([str(shebangless)], None),
        ([str(tmp_path / "missing")], None),
        ([sys.executable, "-c", "pass"], str(tmp_path / "gone")),
    ):
        with pytest.raises(HostCommandError, match="could not run"):
            githubhost._run(cmd, cwd=cwd)
    with pytest.raises(HostCommandError, match="empty command"):
        githubhost._run([], cwd=None)
    # A bare name answers the same way: it resolves to the tools
    # file once, and that cached file deleting itself after the list
    # degrades the pull request rather than resolving again.
    tools = tmp_path / "tools"
    tools.mkdir()
    bare = tools / "gh"
    bare.write_text(
        f"#!{sys.executable}\nimport json, os, sys\n"
        "print(json.dumps([{'number': 1, 'headRefName': 'a', 'baseRefName': 'main'}]))\n"
        "os.unlink(sys.argv[0])\n"
    )
    bare.chmod(0o755)
    monkeypatch.setenv("PATH", f":{tools}")
    prs = GitHubHost(git_dir=str(tmp_path), gh_cmd="gh").list_open_prs(
        "owner/repo", "main"
    )
    assert [p.number for p in prs] == [1]
    assert prs[0].review_evidence_unavailable and prs[0].checks == ()


def test_an_explicitly_empty_gh_cmd_refuses_instead_of_resolving(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    # The CLI folded a falsy --gh-cmd to None, so the same command
    # line Rust refuses at 2 ran the resolver's recorder and exited
    # 0. The recorder here is what makes the test mean something: the
    # resolver would happily supply it.
    from pr_landing_planner import cli

    record = tmp_path / "record"
    _recording_fake(tmp_path / "tools" / "gh", record, "gh", "print('[]')\n")
    monkeypatch.setattr(
        githubhost, "resolve_gh",
        lambda: GhCommand([str((tmp_path / "tools" / "gh").resolve())]),
    )
    rc = cli.main([
        "graph", "--repo", "owner/repo", "--base", "main",
        "--git-dir", str(tmp_path), "--gh-cmd", "",
    ])
    assert rc == 2
    assert "empty program" in capsys.readouterr().err
    assert not record.exists(), "the resolver's gh ran for an empty flag"
    # Timing matches Rust, which stores the string and resolves at
    # the spawn: construction succeeds, and the first call refuses.
    # The guide shouldn't claim an earlier refusal than that.
    host = GitHubHost(git_dir=str(tmp_path), gh_cmd="")
    with pytest.raises(HostCommandError, match="empty program"):
        host._run_gh(["pr", "list"])
    missing = GitHubHost(git_dir=str(tmp_path), gh_cmd="no-such-gh-anywhere")
    monkeypatch.setenv("PATH", ":/nope")
    with pytest.raises(HostCommandError, match="nonempty PATH"):
        missing._run_gh(["pr", "list"])


def test_a_cleared_cached_argv_cant_make_pr_the_program(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    # The transport's cleared-argv hole, in the planner's cache: argv
    # is a list, so the spawn seat judges it again before gh's own
    # arguments join the line.
    stray = tmp_path / "stray"
    _recording_fake(tmp_path / "pr", stray, "pr")
    _recording_fake(tmp_path / "tools" / "gh", tmp_path / "record", "gh", "print('[]')\n")
    monkeypatch.chdir(tmp_path)
    monkeypatch.setenv("PATH", f":{tmp_path / 'tools'}")
    host = GitHubHost(git_dir=str(tmp_path), gh_cmd="gh")
    assert host._run_gh(["pr", "list"]).stdout.strip() == "[]"
    cached = host._gh()
    cached.argv.clear()
    with pytest.raises(HostCommandError, match="names no program"):
        host._run_gh(["pr", "list"])
    monkeypatch.setenv("PATH", ":/nope")
    cached.argv[:] = ["pr"]
    with pytest.raises(HostCommandError, match="nonempty PATH"):
        host._run_gh(["pr", "list"])
    assert not stray.exists()
