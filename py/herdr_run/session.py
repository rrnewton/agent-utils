"""Idempotent bring-up of the server -> workspace -> tab -> pane chain.

Idempotent means: running this twice in a row does the work once and reuses it thereafter, and
running it against partially-existing state completes only the missing part. Each level is resolved
by LOOKING FOR IT (by label) before creating it, so two agents racing to bring up the same project
converge on at most one extra tab rather than a growing pile.

The cache is a pure optimisation and is never trusted. Cached ids are re-validated against the live
session (the pane still exists, still belongs to a tab with the expected label, and is alive) before
use; any mismatch discards the cache and re-resolves from labels. A cache that could go stale and be
believed would be a proxy for the real session state, which is precisely the failure mode to avoid.

Alive matters because a failed Herdr restore leaves its pane listed but process-less: the listing
carries a restore error, or ``process-info`` answers ``pane_not_found`` for a pane the listing still
shows. On either resolution path such a pane in the command workspace is replaced -- its tab closed
and re-created under the same label, under the resolution lock and the pane's own lock -- instead of
being handed back on every run. Weaker evidence closes nothing.
"""

from __future__ import annotations

import fcntl
import itertools
import json
import os
import time
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass
from typing import TYPE_CHECKING

from herdr_run import output
from herdr_run.audit import make_private_dirs
from herdr_run.client import HerdrClient, Pane
from herdr_run.config import Config, render_tab_name
from herdr_run.errors import HerdrUnavailable
from herdr_run.state import open_lock_file, pane_lock_path, session_lock_path
from herdr_run.textfmt import json_text, os_error_text, quote, strict_json_loads

if TYPE_CHECKING:
    from herdr_run.evict import PaneReservation

__all__ = ["Target", "resolve_target", "tab_label_for", "cache_path"]


@dataclass(frozen=True)
class Target:
    """The resolved pane, plus what had to be created to get there (for the audit record)."""

    workspace_id: str
    tab_id: str
    pane_id: str
    workspace_label: str
    tab_label: str
    created: tuple[str, ...]
    from_cache: bool
    #: The pane lock, when resolution took this tab over from another agent and must hand the lock
    #: it judged the tab under to the run (:func:`herdr_run.evict.reuse_idle_tab`).
    reservation: PaneReservation | None = None


def tab_label_for(config: Config, agent: str) -> str:
    """Expand the project's restricted tab-name schema."""
    project = os.path.basename(os.path.abspath(config.project_root)) or "project"
    return render_tab_name(config.tab_name, agent=agent, project=project)


def cache_path(config: Config) -> str:
    """Path of the resolved-session cache. A pure optimisation; always re-validated before use."""
    return os.path.join(config.project_root, config.spool_dir, "session-cache.json")


@dataclass(frozen=True)
class _CacheRecord:
    """One cache entry: the ids it points at and the labels they were resolved from."""

    workspace_id: str
    tab_id: str
    pane_id: str
    workspace_label: str | None
    tab_label: str | None


#: Distinguishes temporary cache files written by one process, so two threads never collide.
_TEMPORARY_SEQUENCE = itertools.count()


def _read_cache_document(path: str) -> dict[str, object] | None:
    try:
        with open(path, "rb") as handle:
            payload = handle.read()
        document = strict_json_loads(payload.decode("utf-8"))
    except (OSError, UnicodeError, ValueError):
        return None
    return document if isinstance(document, dict) else None


def _load_cache(path: str, key: str) -> _CacheRecord | None:
    document = _read_cache_document(path)
    if document is None:
        return None
    entry = document.get(key)
    if not isinstance(entry, dict):
        return None
    ids = [entry.get(name) for name in ("workspace_id", "tab_id", "pane_id")]
    labels = [entry.get(name) for name in ("workspace_label", "tab_label")]
    if not all(isinstance(value, str) for value in ids):
        return None
    if not all(value is None or isinstance(value, str) for value in labels):
        return None
    return _CacheRecord(
        workspace_id=str(ids[0]),
        tab_id=str(ids[1]),
        pane_id=str(ids[2]),
        workspace_label=labels[0] if isinstance(labels[0], str) else None,
        tab_label=labels[1] if isinstance(labels[1], str) else None,
    )


def _store_cache(path: str, key: str, target: Target) -> None:
    parent = os.path.dirname(path)
    make_private_dirs(parent)
    # Serialize the whole read/modify/write. Without this, two agents resolving different tabs can
    # both read the old document and the later rename silently loses the earlier cache entry.
    flags = (
        os.O_CREAT
        | os.O_RDWR
        | getattr(os, "O_CLOEXEC", 0)
        | getattr(os, "O_NOFOLLOW", 0)
    )
    lock_descriptor = os.open(f"{path}.lock", flags, 0o600)
    try:
        os.fchmod(lock_descriptor, 0o600)
    except OSError:
        os.close(lock_descriptor)
        raise
    with os.fdopen(lock_descriptor, "r+b") as lock:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
        entries: dict[str, object] = _read_cache_document(path) or {}
        entries[key] = {
            "workspace_id": target.workspace_id,
            "tab_id": target.tab_id,
            "pane_id": target.pane_id,
            "workspace_label": target.workspace_label,
            "tab_label": target.tab_label,
        }
        encoded = (
            json_text(entries, indent=2) + "\n"
        ).encode("utf-8")
        # A unique temporary plus rename keeps readers from seeing a torn file, including callers
        # in another thread of this process. The name and the fsync match the native edition.
        temporary = os.path.join(
            parent, f".session-cache.{os.getpid()}.{next(_TEMPORARY_SEQUENCE)}.tmp"
        )
        try:
            descriptor = os.open(
                temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_CLOEXEC", 0), 0o600
            )
            try:
                os.fchmod(descriptor, 0o600)
                view = memoryview(encoded)
                while view:
                    view = view[os.write(descriptor, view) :]
                os.fsync(descriptor)
            finally:
                os.close(descriptor)
            os.replace(temporary, path)
        except OSError:
            try:
                os.unlink(temporary)
            except OSError:
                pass
            raise
        os.chmod(path, 0o600)


def _pane_of_tab(client: HerdrClient, workspace_id: str, tab_id: str) -> str:
    panes = [pane for pane in client.panes(workspace_id) if pane.tab_id == tab_id]
    if not panes:
        raise HerdrUnavailable(f"tab {tab_id} has no pane")
    if len(panes) > 1:
        # A split tab is ambiguous: "the" pane is no longer well defined, and picking one silently
        # would mean typing into whichever pane happened to sort first.
        ids = ", ".join(pane.pane_id for pane in panes)
        raise HerdrUnavailable(
            f"tab {tab_id} has {len(panes)} panes ({ids}); herdr-run needs an unsplit tab. "
            "Close the extra panes or point tab_name at a different tab."
        )
    return panes[0].pane_id


def _enforce_pane_cap(
    client: HerdrClient, config: Config, workspace_id: str, agent: str, proc_root: str = "/proc"
) -> None:
    """Make room for ONE more tab once the workspace is already at ``max_panes``, or refuse.

    Agents are coined continuously and every one that runs a command leaves a tab behind; nothing
    closes them, so the command workspace grows without bound until the Herdr server itself becomes
    the bottleneck (measured: 260 panes, >1000% CPU, every control call timing out). A ceiling turns
    that slow collapse into one legible refusal naming the tool that fixes it.

    Checked ONLY on the create path. An agent whose tab already exists must never be locked out of
    it -- a cap that can break work in progress is a cap that gets switched off -- and a cap that
    refused an existing tab would also make the failure arrive at a random later moment rather than
    when a new tab is actually being added.

    At the cap, the least-recently-used tab whose shell is provably idle is closed first (see
    :mod:`herdr_run.evict`); the refusal is reserved for a workspace in which every tab is busy.
    """
    # Imported here, not at module level: evict reaches session through sweep.
    from herdr_run.evict import describe_skipped, evict_one

    if config.max_panes <= 0:
        return
    existing = len(client.panes(workspace_id))
    # Bounded: a close that the listing never reflects must not turn into closing every tab.
    budget = max(existing - config.max_panes, 0) + 1
    skipped: list[tuple[str, str]] = []
    while existing >= config.max_panes and budget > 0:
        budget -= 1
        outcome = evict_one(client, config, workspace_id, agent, proc_root)
        if isinstance(outcome, list):
            skipped = outcome
            break
        existing = len(client.panes(workspace_id))
    if existing < config.max_panes:
        return
    source = config.source_path or "your .herdr-run.yaml"
    message = (
        f"workspace {quote(config.workspace)} already holds {existing} pane(s) and max_panes is "
        f"{config.max_panes}; refusing to open a tab for this agent. Run 'herdr-run reap' to see "
        f"which tabs are provably finished and can be closed, or raise max_panes in {source} "
        "(0 disables the cap)."
    )
    if skipped:
        message += " " + describe_skipped(skipped)
    raise HerdrUnavailable(message)


def _decode_quoted(text: str) -> str:
    """Undo :func:`herdr_run.textfmt.quote` escaping, so escaped JSON can be parsed.

    A failed control call's detail is shown through ``display()``, which quotes the whole
    detail when Herdr's error text holds a line break or a non-ASCII character (a deleted
    directory's name, say). The envelope is still in there, escaped; decoding the escapes
    (``\\"``, ``\\\\``, ``\\n``, ``\\r``, ``\\t``, ``\\u{hex}``) recovers it.
    """
    out: list[str] = []
    index = 0
    while index < len(text):
        character = text[index]
        if character != "\\" or index + 1 >= len(text):
            out.append(character)
            index += 1
            continue
        following = text[index + 1]
        if following == "u" and text[index + 2 : index + 3] == "{":
            end = text.find("}", index + 3)
            if end > 0:
                try:
                    out.append(chr(int(text[index + 3 : end], 16)))
                    index = end + 1
                    continue
                except (ValueError, OverflowError):
                    pass
            out.append(character)
            index += 1
        elif following == "n":
            out.append("\n")
            index += 2
        elif following == "r":
            out.append("\r")
            index += 2
        elif following == "t":
            out.append("\t")
            index += 2
        elif following in ('"', "\\"):
            out.append(following)
            index += 2
        else:
            out.append(character)
            index += 1
    return "".join(out)


def _quoted_detail(error_text: str) -> str | None:
    """The ``display()``-quoted detail in a failure message, when it is quoted at all.

    Failure text is ``<purpose>: <detail>``. ``display()`` wraps the whole detail in
    ``"..."``; decoding is offered only when the detail (everything after the purpose
    separator) starts AND ends with a quote. Escaped quotes inside an unquoted detail (a
    stderr line that merely contains ``\\"``) are not a quoted detail and never decode.
    """
    _purpose, separator, detail = error_text.partition(": ")
    segment = (detail if separator else error_text).strip()
    if len(segment) >= 2 and segment.startswith('"') and segment.endswith('"'):
        return segment
    return None


def _error_code(error_text: str) -> str | None:
    """Herdr's error code from a failed control call's text, or ``None`` when unparseable.

    The code is read out of the parsed JSON envelope, never matched as a substring: an error
    body that merely mentions a code (another code's message, a non-JSON preview, a timeout
    that never reached Herdr) yields ``None``, and ``None`` is not evidence of anything.
    The text is tried as-is and with ``display()`` quoting undone.
    """
    if "herdr returned non-JSON output:" in error_text:
        # That message reports a call that SUCCEEDED (exit 0) with unparseable stdout; the
        # quoted preview is stdout content, never a Herdr error envelope, however much it
        # looks like one.
        return None
    candidates = [error_text]
    quoted = _quoted_detail(error_text)
    if quoted is not None:
        candidates.append(_decode_quoted(quoted))
    for candidate in candidates:
        start = candidate.find("{")
        if start < 0:
            continue
        try:
            document, _end = json.JSONDecoder().raw_decode(candidate[start:])
        except ValueError:
            continue
        if not isinstance(document, dict):
            continue
        error = document.get("error")
        if isinstance(error, dict) and isinstance(error.get("code"), str):
            return str(error["code"])
    return None


def _is_pane_not_found(error_text: str) -> bool:
    """Did a failed control call answer with Herdr's ``pane_not_found`` error ENVELOPE?"""
    return _error_code(error_text) == "pane_not_found"


def _dead_pane_reason(
    client: HerdrClient, pane: Pane, *, server_just_started: bool = False
) -> str | None:
    """Positive evidence that ``pane`` is dead, or ``None`` when it is not proven dead.

    A pane left behind by a failed Herdr restore is still listed, but it has no process.
    ``process-info`` is always asked (one call): a pane whose process answers is alive, even
    when the listing still carries a restore error -- a person may have restarted the pane
    in place after the failed restore. Death needs ``process-info`` to answer with the
    ``pane_not_found`` error envelope: it is the only code that names a missing process,
    and an envelope with any other code proves Herdr answered, not that the process is
    gone. A restore error whose ``process-info`` failed WITHOUT an envelope (a timeout, an
    invoke failure) is refused outright (exit 69): behind that timeout the pane may be
    live. Any other failure is NOT evidence: failing closed only costs a refused
    replacement, while closing a live or human-used pane would destroy work. The restore
    error still matters: it is what lets a ``pane_not_found`` count on the run that just
    started the server, and what turns an unenveloped failure into a refusal.

    When this run just started the Herdr server, the session may still be restoring: only a
    restore error confirmed by the silent process counts, and a bare ``pane_not_found`` is
    left for the next run.
    """
    try:
        client.process_info(pane.pane_id)
    except HerdrUnavailable as exc:
        code = _error_code(str(exc))
        if code == "pane_not_found":
            if server_just_started and not pane.restore_error:
                return None
            return "pane process-info reports pane_not_found"
        if pane.restore_error and code is None:
            # A restore error plus a failure that never became a Herdr error envelope (a
            # control-call timeout, an invoke failure) proves nothing either way: the pane
            # may have been restarted in place and be live behind the timeout. Refuse
            # plainly rather than close on a guess or hand back a possibly-dead pane.
            raise HerdrUnavailable(
                f"pane {quote(pane.pane_id)} carries a restore error, but process-info "
                f"failed without a Herdr error envelope ({exc}); refusing to judge it"
            ) from exc
        # Any other envelope code proves Herdr answered, not that the process is gone:
        # only pane_not_found names a missing process, so nothing else counts as death.
        return None
    return None


def _replace_dead_pane(
    client: HerdrClient,
    config: Config,
    workspace_id: str,
    tab_id: str,
    pane: Pane,
    tab_label: str,
    cwd: str,
    created: list[str],
    *,
    server_just_started: bool = False,
) -> str:
    """Close a proven-dead pane's tab and re-create it under the same label; return the tab id.

    Only ever called for a pane in the configured command workspace, under the account-global
    resolution lock. The pane's own lock is taken without waiting (the same lock reap takes
    before a close), and the pane is re-listed and re-judged under it, so a pane another
    invocation just re-created is never closed. The re-list must still show the tab holding
    exactly this one pane: closing a tab that gained a live sibling in the meantime would
    kill that sibling. A close that fails leaves the session as it is; a re-create that
    fails has already closed the old tab, and the next run re-creates it (the cache is not
    republished, so the next resolution finds no tab under the label). Failures are reported
    plainly (exit 69); there is no retry loop.
    """
    lock = open_lock_file(pane_lock_path(pane.pane_id))
    try:
        try:
            fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise HerdrUnavailable(
                f"pane {quote(pane.pane_id)} looks dead, but another herdr-run holds its pane "
                "lock; not replacing it"
            ) from None
        except OSError as exc:
            raise HerdrUnavailable(
                f"cannot lock dead pane {quote(pane.pane_id)} before replacing it: "
                f"{os_error_text(exc)}"
            ) from exc
        # Re-judged first, then re-listed, then closed at once: the gap between the last
        # check and the close holds nothing but the listing it is checked against.
        reason = _dead_pane_reason(client, pane, server_just_started=server_just_started)
        if reason is None:
            # Another invocation re-created the pane in the meantime: use it as it stands.
            return tab_id
        try:
            listed = client.panes(workspace_id)
        except HerdrUnavailable as exc:
            raise HerdrUnavailable(
                f"cannot re-list panes before replacing dead pane {quote(pane.pane_id)}: {exc}"
            ) from exc
        current = next((item for item in listed if item.pane_id == pane.pane_id), None)
        if current is None or current.tab_id != tab_id or current.workspace_id != workspace_id:
            raise HerdrUnavailable(
                f"pane {quote(pane.pane_id)} changed before it could be replaced; "
                "leaving the session as it is"
            )
        siblings = [item for item in listed if item.tab_id == tab_id]
        if len(siblings) != 1:
            raise HerdrUnavailable(
                f"tab {quote(tab_id)} held one pane when surveyed but holds {len(siblings)} "
                "now; refusing to close it with a live sibling inside"
            )
        if pane.restore_error and not current.restore_error:
            # The verdict leaned on the surveyed listing's restore error; if Herdr has
            # since cleared it (a restart in place), that evidence is gone.
            raise HerdrUnavailable(
                f"pane {quote(pane.pane_id)} no longer carries its restore error; "
                "refusing to replace it on stale evidence"
            )
        try:
            client.close_tab(tab_id)
        except HerdrUnavailable as exc:
            raise HerdrUnavailable(
                f"cannot close dead restored pane {quote(pane.pane_id)} (tab {quote(tab_id)}): "
                f"{exc}; leaving the session as it is"
            ) from exc
        try:
            new_tab_id = client.create_tab(workspace_id=workspace_id, label=tab_label, cwd=cwd)
        except HerdrUnavailable as exc:
            raise HerdrUnavailable(
                f"closed dead restored pane {quote(pane.pane_id)} (tab {quote(tab_id)}) but "
                f"cannot re-create its tab: {exc}; the next run will re-create it"
            ) from exc
        created.append("tab")
        output.diagnostic(
            f"herdr-run: replaced dead restored pane {quote(pane.pane_id)} "
            f"(tab {quote(tab_id)}) in workspace {quote(config.workspace)}: {reason}"
        )
        return new_tab_id
    finally:
        lock.close()


def _replace_if_dead(
    client: HerdrClient,
    config: Config,
    workspace_id: str,
    tab_id: str,
    tab_label: str,
    cwd: str,
    created: list[str],
    *,
    server_just_started: bool = False,
) -> str:
    """Replace ``tab_id``'s pane when it is proven dead; otherwise return ``tab_id`` unchanged."""
    panes = [pane for pane in client.panes(workspace_id) if pane.tab_id == tab_id]
    if len(panes) != 1:
        # No pane (the caller reports it) or a split tab (refused as ambiguous): neither is a
        # dead-pane replacement, and closing anything here would be a guess.
        return tab_id
    if _dead_pane_reason(client, panes[0], server_just_started=server_just_started) is None:
        return tab_id
    return _replace_dead_pane(
        client,
        config,
        workspace_id,
        tab_id,
        panes[0],
        tab_label,
        cwd,
        created,
        server_just_started=server_just_started,
    )


def _cache_still_valid(
    client: HerdrClient,
    cached: _CacheRecord,
    workspace_label: str,
    tab_label: str,
) -> bool:
    # A recorded label that disagrees with the current one fails closed without asking Herdr.
    if cached.workspace_label is not None and cached.workspace_label != workspace_label:
        return False
    if cached.tab_label is not None and cached.tab_label != tab_label:
        return False
    if not client.pane_exists(cached.pane_id):
        return False
    try:
        # IDs may be reused after a server restart. Validate the workspace label as well as the
        # pane/tab relationship before trusting the cached destination. A lookup that fails is a
        # cache MISS, never a failed run: the label-based path asks the same questions again.
        if client.workspace_id_for_label(workspace_label) != cached.workspace_id:
            return False
        if client.tab_id_for_label(cached.workspace_id, tab_label) != cached.tab_id:
            return False
    except HerdrUnavailable:
        return False
    matched = next(
        (
            pane
            for pane in client.panes(cached.workspace_id)
            if pane.pane_id == cached.pane_id
            and pane.tab_id == cached.tab_id
            and pane.workspace_id == cached.workspace_id
        ),
        None,
    )
    if matched is None:
        return False
    # Liveness is part of re-validation: a pane left dead by a failed restore still satisfies
    # every id/label check above, so without this the cache would hand back a pane with no
    # process behind it on every run.
    return _dead_pane_reason(client, matched) is None


@contextmanager
def _session_resolution_lock() -> Iterator[None]:
    """Serialize all account-global Herdr session discovery and creation."""
    path = session_lock_path()
    handle = open_lock_file(path)
    try:
        try:
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX)
        except OSError as exc:
            raise HerdrUnavailable(
                f"cannot lock Herdr session resolution at {path}: {exc}"
            ) from exc
        yield
    finally:
        # Closing releases `flock` even when the protected operation raised.
        handle.close()


def resolve_target(
    client: HerdrClient, config: Config, agent: str, *, use_cache: bool = True
) -> Target:
    """Bring up (or reuse) the workspace/tab/pane for ``agent`` and return the resolved ids."""
    with _session_resolution_lock():
        return _resolve_target_locked(client, config, agent, use_cache=use_cache)


def _resolve_target_locked(
    client: HerdrClient, config: Config, agent: str, *, use_cache: bool
) -> Target:
    """Resolve a target while the account-global session lock is held."""
    tab_label = tab_label_for(config, agent)
    # An absolute path is passed through exactly as written, and the pane's `cd` resolves it; a
    # relative one is resolved lexically against the project root.
    cwd = config.cwd or config.project_root
    if not os.path.isabs(cwd):
        cwd = os.path.normpath(os.path.join(config.project_root, cwd))
    key = f"{config.workspace}\x00{tab_label}"
    path = cache_path(config)

    created: list[str] = []
    if client.ensure_server():
        created.append("server")

    if use_cache and not created:
        cached = _load_cache(path, key)
        if cached is not None and _cache_still_valid(
            client, cached, config.workspace, tab_label
        ):
            return Target(
                workspace_id=cached.workspace_id,
                tab_id=cached.tab_id,
                pane_id=cached.pane_id,
                workspace_label=config.workspace,
                tab_label=tab_label,
                created=(),
                from_cache=True,
            )

    workspace_id = client.workspace_id_for_label(config.workspace)
    tab_id: str | None = None
    reservation: PaneReservation | None = None
    if workspace_id is None:
        # A new workspace arrives with one default tab; rename it into our schema instead of adding
        # a second one, so the common first-run case leaves exactly one tab behind.
        workspace_id, root_tab_id, _root_pane_id = client.create_workspace(
            label=config.workspace, cwd=cwd
        )
        client.rename_tab(root_tab_id, tab_label)
        tab_id = root_tab_id
        created.extend(["workspace", "tab"])
    else:
        tab_id = client.tab_id_for_label(workspace_id, tab_label)
        if tab_id is not None:
            tab_id = _replace_if_dead(
                client,
                config,
                workspace_id,
                tab_id,
                tab_label,
                cwd,
                created,
                server_just_started="server" in created,
            )
        if tab_id is None:
            # Imported here, not at module level: evict reaches session through sweep.
            from herdr_run.evict import reuse_idle_tab

            reuse = reuse_idle_tab(
                client, config, workspace_id, agent, tab_label, now=time.time()
            )
            if reuse is not None:
                reservation = reuse.reservation
                tab_id = reuse.tab_id
            else:
                _enforce_pane_cap(client, config, workspace_id, agent)
                tab_id = client.create_tab(
                    workspace_id=workspace_id, label=tab_label, cwd=cwd
                )
                created.append("tab")

    try:
        pane_id = _pane_of_tab(client, workspace_id, tab_id)
    except BaseException:
        if reservation is not None:
            reservation.lock.close()
        raise
    if reservation is not None and reservation.pane_id != pane_id:
        # Judged unsplit under the lock a moment ago; a different pane now means somebody
        # rearranged the tab, and the lock held is not this pane's.
        reservation.lock.close()
        raise HerdrUnavailable(
            f"tab {tab_id} was taken over for this agent with pane {reservation.pane_id} but now "
            f"holds pane {pane_id}; nothing was executed"
        )
    target = Target(
        workspace_id=workspace_id,
        tab_id=tab_id,
        pane_id=pane_id,
        workspace_label=config.workspace,
        tab_label=tab_label,
        created=tuple(created),
        from_cache=False,
        reservation=reservation,
    )
    try:
        _store_cache(path, key, target)
    except OSError:
        # The cache is an optimisation; failing to persist it must never fail the run.
        pass
    return target
