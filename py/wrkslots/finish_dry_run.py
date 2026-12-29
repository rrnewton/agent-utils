"""Inspect one slot without creating a handoff or changing its state."""

from __future__ import annotations

import json
import os
import re
import shutil
import stat
import subprocess
from collections.abc import Callable
from pathlib import Path

from . import cli


READ_ONLY_GIT = {"GIT_OPTIONAL_LOCKS": "0", "GIT_NO_LAZY_FETCH": "1"}
_CARGO_METADATA = {"CACHEDIR.TAG", ".rustc_info.json", ".cargo-lock"}
_CARGO_PROFILE = {"debug", "release", "doc", "dev", "test", "bench", "check"}
_CARGO_ARTIFACT = re.compile(r".+-[a-f0-9]{16}(?:\.[A-Za-z0-9_.-]+)?")
_CONTAINER_ID = re.compile(r"[a-f0-9]{12,64}")


def _git(vcs: cli._GitVcs, path: Path, *args: str, input_text: str | None = None) -> str:
    return vcs._run(
        path, args, env_overrides=READ_ONLY_GIT, input_text=input_text,
        timeout_seconds=30, timeout_refusal=f"Git {args[0]} timed out while inspecting {path}",
    ).stdout


def _compiler_output(checkout: Path, relative: Path, targets: dict[Path, bool]) -> bool:
    """Recognize compiler-owned shapes; a target ancestor alone is insufficient."""
    parts = relative.parts
    if "target" not in parts:
        return False
    target_index = parts.index("target")
    target = checkout.joinpath(*parts[:target_index + 1])
    if target not in targets:
        targets[target] = not target.is_symlink() and cli._is_cargo_target_dir(target)
    if not targets[target]:
        return False
    remainder = parts[target_index + 1:]
    if len(remainder) == 1:
        return remainder[0] in _CARGO_METADATA
    if not remainder or remainder[0] not in _CARGO_PROFILE:
        return False
    if len(remainder) == 2:
        return remainder[1] in _CARGO_METADATA
    if len(remainder) == 3 and remainder[1] == "deps":
        return _CARGO_ARTIFACT.fullmatch(remainder[2]) is not None
    if len(remainder) < 4 or _CARGO_ARTIFACT.fullmatch(remainder[2]) is None:
        return False
    if remainder[1] == ".fingerprint" and len(remainder) == 4:
        return remainder[3] == "invoked.timestamp" or remainder[3].startswith(
            ("bin-", "lib-", "dep-", "test-", "build-script-", "run-build-script-", "output-")
        )
    if remainder[1] == "incremental" and len(remainder) == 5 and remainder[3].startswith("s-"):
        return remainder[4] in {"dep-graph.bin", "query-cache.bin", "work-products.bin"} or (
            remainder[4].endswith((".o", ".rmeta"))
        )
    return False


def _outbound_link(path: Path, root: Path) -> bool:
    target = Path(os.path.normpath(path.parent / os.readlink(path)))
    return not target.is_relative_to(root)


def _checkout_files(vcs: cli._GitVcs, checkout: Path, root: Path) -> list[tuple[str, str]]:
    status = _git(vcs, checkout, "status", "--porcelain=v2", "--untracked-files=all")
    findings = [("changed file", f"{checkout}: {entry}") for entry in status.splitlines()]
    findings.extend(("unfinished Git operation", str(path)) for path in vcs.operation_paths(checkout))
    stashes = _git(vcs, checkout, "stash", "list", "--format=%H")
    findings.extend(("shared stash", f"{checkout}: {commit}") for commit in stashes.splitlines())
    targets: dict[Path, bool] = {}
    ignored = _git(vcs, checkout, "ls-files", "--others", "--ignored", "--exclude-standard", "-z", "--", ".")
    for name in filter(None, ignored.split("\0")):
        relative = Path(name)
        path = checkout / relative
        mode = path.lstat().st_mode
        if stat.S_ISLNK(mode):
            label = "symlink leaves slot" if _outbound_link(path, root) else "ignored symlink"
            findings.append((label, str(path)))
        elif not stat.S_ISREG(mode) or not _compiler_output(checkout, relative, targets):
            findings.append(("ignored file", str(path)))
    indexed = _git(vcs, checkout, "ls-files", "--stage", "-z", "--", ".")
    for entry in filter(None, indexed.split("\0")):
        mode, _, name = entry.partition("\t")
        if not mode.startswith("120000 "):
            continue
        path = checkout / name
        if path.is_symlink() and _outbound_link(path, root):
            findings.append(("symlink leaves slot", str(path)))
    return findings


def _private_ref_roots(vcs: cli._GitVcs, path: Path, root: Path) -> list[str]:
    """Collect all local commit roots when the Git object store would be lost."""
    refs = _git(vcs, path, "for-each-ref", "--format=%(refname)").splitlines()
    peeled = _git(
        vcs, path, "cat-file", "--batch-check=%(objectname) %(objecttype)",
        input_text="".join(f"{ref}^{{commit}}\n" for ref in refs),
    ).splitlines()
    if len(peeled) != len(refs):
        raise cli.Refusal("the local ref inventory is incomplete")
    commits = set()
    for ref, result in zip(refs, peeled, strict=True):
        sha, _, kind = result.partition(" ")
        if kind != "commit" or cli.SHA_RE.fullmatch(sha) is None:
            raise cli.Refusal(f"local ref {ref} could not be accounted for as a commit")
        commits.add(sha)
    worktrees = _git(vcs, path, "worktree", "list", "--porcelain", "-z")
    for item in filter(None, worktrees.split("\0\0")):
        fields = item.split("\0")
        if not fields[0].startswith("worktree "):
            raise cli.Refusal("Git returned an incomplete worktree inventory")
        worktree = Path(fields[0].removeprefix("worktree "))
        if not worktree.is_absolute() or not worktree.is_relative_to(root):
            raise cli.Refusal(f"an external worktree depends on this Git storage: {worktree}")
        if "bare" in fields:
            continue
        heads = [line.removeprefix("HEAD ") for line in fields if line.startswith("HEAD ")]
        if len(heads) != 1 or cli.SHA_RE.fullmatch(heads[0]) is None:
            raise cli.Refusal(f"no complete Git head evidence for worktree {worktree}")
        commits.add(heads[0])
    return sorted(commits)


def _unpublished(
    vcs: cli._GitVcs, checkout: cli.Checkout, path: Path, root: Path, *, private_common: bool
) -> list[tuple[str, str]]:
    if _git(vcs, path, "rev-parse", "--is-shallow-repository").strip() != "false":
        raise cli.Refusal("cannot establish publication from a shallow checkout")
    authority = vcs.remote_authority(path, checkout.remote, env_overrides=READ_ONLY_GIT)
    if authority.sha256 != checkout.remote_url_sha256:
        raise cli.Refusal("the configured remote differs from the registered authority")
    vcs.assert_remote_distinct_from_repositories(
        path, authority, (path, vcs.common_directory(path)),
    )
    with vcs._isolated_remote(path, checkout.remote, authority, own_objects=True) as (
        isolated, environment,
    ):
        advertised = vcs._ls_remote_inventory(
            isolated, authority.url, heads_only=True, env_overrides=environment,
            timeout_seconds=30,
        )
    tips = sorted(set(advertised.values()))
    objects = _git(
        vcs, path, "cat-file", "--batch-check=%(objectname) %(objecttype)",
        input_text="".join(f"{tip}\n" for tip in tips),
    )
    known = {line.removesuffix(" commit") for line in objects.splitlines() if line.endswith(" commit")}
    if private_common:
        roots = _private_ref_roots(vcs, path, root)
    else:
        head = _git(vcs, path, "rev-parse", "--verify", "HEAD").strip()
        recorded = _git(vcs, path, "rev-parse", "--verify", f"refs/heads/{checkout.branch}").strip()
        roots = [head, recorded, f"^{checkout.start_point}"]
    commits = _git(
        vcs, path, "rev-list", "--stdin",
        input_text="".join(f"{ref}\n" for ref in [*roots, *(f"^{tip}" for tip in sorted(known))]),
    )
    label = "unverified commit" if known != set(tips) else "unpublished commit"
    return [(label, f"{path}: {commit}") for commit in commits.splitlines()]


def _container_holders(root: Path) -> list[tuple[str, str]]:
    podman = shutil.which("podman")
    if podman is None:
        raise cli.Refusal("Podman is unavailable; stopped container mounts could not be checked")

    def read(*args: str) -> str:
        result = subprocess.run(
            [podman, "--remote=false", *args], cwd="/", stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, text=True, check=False, timeout=15,
        )
        if result.returncode != 0:
            raise cli.Refusal("the local Podman container inventory could not be read")
        return result.stdout

    ids = read("ps", "--all", "--no-trunc", "--format", "{{.ID}}").splitlines()
    if not ids:
        return []
    if any(_CONTAINER_ID.fullmatch(item) is None for item in ids):
        raise cli.Refusal("Podman returned an invalid container identity")
    records = json.loads(read("container", "inspect", *ids))
    if not isinstance(records, list) or any(not isinstance(item, dict) for item in records):
        raise cli.Refusal("Podman returned a malformed container inventory")
    if sorted(item.get("Id", "") for item in records) != sorted(ids):
        raise cli.Refusal("the Podman container inventory changed while reading mounts")
    findings: list[tuple[str, str]] = []
    for item in records:
        if "Mounts" not in item:
            raise cli.Refusal("Podman omitted the container mount inventory")
        mounts = item["Mounts"]
        if mounts is None:
            mounts = []
        if not isinstance(mounts, list) or any(
            not isinstance(mount, dict) or not isinstance(mount.get("Source"), str)
            for mount in mounts
        ):
            raise cli.Refusal("Podman returned malformed container mount evidence")
        for mount in mounts:
            source = Path(mount["Source"])
            if source.is_absolute():
                resolved = source.resolve()
                if resolved.is_relative_to(root) or root.is_relative_to(resolved):
                    findings.append(("container mount", f"{item['Id']}: {source}"))
    return findings


def _mount_holders(root: Path, mounts: tuple[cli._MountEntry, ...]) -> list[tuple[str, str]]:
    findings: list[tuple[str, str]] = []
    for mount in mounts:
        source = Path(os.fsdecode(cli._mountinfo_unescape(mount.source)))
        if mount.point.is_relative_to(root) or (source.is_absolute() and source.is_relative_to(root)):
            findings.append(("mount", f"{mount.point} ({source})"))
        elif mount.device is not None and source.name.startswith("loop"):
            major, minor = mount.device
            backing = Path(f"/sys/dev/block/{major}:{minor}/loop/backing_file")
            try:
                backing_path = Path(backing.read_text().strip())
            except FileNotFoundError:
                continue
            if backing_path.is_absolute() and backing_path.is_relative_to(root):
                findings.append(("mounted image", f"{mount.point} ({backing_path})"))
    return findings


def inspect_slot(config: cli.Config, record: cli.ActiveRecord) -> list[tuple[str, str]]:
    """Collect observed loss and use blockers, including incomplete checks."""
    root = cli._record_slot_directory(config, record)
    findings: list[tuple[str, str]] = []

    def check(label: str, collect: Callable[[], list[tuple[str, str]]]) -> None:
        try:
            findings.extend(collect())
        except (cli.Refusal, cli.StateError, OSError, ValueError, TypeError, subprocess.TimeoutExpired) as exc:
            findings.append(("inspection incomplete", f"{label}: {exc}"))

    try:
        mounts = cli._read_self_mount_entries()
        findings.extend(_mount_holders(root, mounts))
    except (cli.Refusal, OSError) as exc:
        return [("inspection incomplete", f"mount table: {exc}")]
    check("containers", lambda: _container_holders(root))
    findings.append((
        "inspection incomplete",
        "container coverage is limited to the invoking user's Podman store; "
        "no complete storage authority is configured for this slot",
    ))

    def process_findings() -> list[tuple[str, str]]:
        budget = cli._ReadOnlyCommandBudget.start(
            timeout_seconds=30, stdout_limit=8 * 1024 * 1024, stderr_limit=1024 * 1024,
            census_context=f"finish dry-run for {record.slot}",
        )
        census = cli._capture_process_path_census([root], budget=budget, include_owner_cgroups=False)
        return [
            ("running program", f"PID {pid}: {kind}={detail}")
            for pid, slot, kind, detail in census.matches
            if slot == str(root) and pid != os.getpid()
        ]

    check("processes", process_findings)
    if any(mount.point.is_relative_to(root) for mount in mounts):
        findings.append(("inspection incomplete", "Git and files were not read across a mount in the slot"))
        return sorted(set(findings))
    try:
        cli._assert_record_paths(config, record)
        cli._assert_slot_contents(config, record)
    except (cli.Refusal, OSError) as exc:
        findings.append(("inspection incomplete", f"slot: {exc}"))
        return sorted(set(findings))

    vcs = cli._GitVcs()
    registered = {
        cli._stored_path(config, checkout.path, "checkout path"): checkout
        for checkout in record.checkouts
    }
    private_remotes: dict[Path, str] = {}
    for path, checkout in registered.items():
        if checkout.vcs != "git":
            findings.append(("inspection incomplete", f"{path}: Git checkout required"))
            continue
        try:
            _, repository = cli._stored_repository_path(config, checkout.repository)
            vcs.verify_existing_worktree(repository, path)
            common = vcs.common_directory(path).resolve(strict=True)
        except (cli.Refusal, cli.StateError, OSError) as exc:
            findings.append(("inspection incomplete", f"{path}: {exc}"))
            continue
        check(str(path), lambda: _checkout_files(vcs, path, root))
        private_common = common.is_relative_to(root)
        if not private_common:
            check(f"{path} publication", lambda: _unpublished(vcs, checkout, path, root, private_common=False))
        elif common not in private_remotes:
            private_remotes[common] = checkout.remote_url_sha256
            check(f"{path} publication", lambda: _unpublished(vcs, checkout, path, root, private_common=True))
        elif private_remotes[common] != checkout.remote_url_sha256:
            findings.append(("inspection incomplete", f"{common}: conflicting registered remote authorities"))
        check(f"{path} worktree registrations", lambda: [
            ("inspection incomplete", f"nested worktree {other} needs inspection")
            for other in vcs.listed_worktrees(repository)
            if other not in registered and other.is_relative_to(root)
        ])
    return sorted(set(findings))
