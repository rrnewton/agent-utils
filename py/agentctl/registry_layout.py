"""Where an agentctl registry keeps each agent, and moving it there (#593 registry-agents-subdir).

A registry holds a few fixed items and several collections that grow with the number of agents.
Every such collection has a subdirectory of its own, so the fixed items stay in plain sight
however many agents have come and gone (layout 2)::

    REGISTRY/
      profiles.json, coordinator.json, restore.json, landing-queue.json    fixed
      .identity.lock, .coordinator.lock, .restore.lock, .chat_binding.lock fixed, registry-wide
      agents/<name>/            one directory per active agent
      agents/agent.json         the layout tripwire; never an agent
      locks/<name>.lock         the agent's lifecycle lock
      locks/<name>.rank.lock    its rank companion, for ranked waiters
      locks/<name>.viewer.lock  its headless-viewer lock (#2791)
      archive/<name>-<token>/   retired agents
      .progress/, .waiting/, .renames/, .revives/, .inbox/                 other collections

Layout 1, written by every build before this module, kept each agent directory at
``REGISTRY/<name>/`` and its locks at ``REGISTRY/.<name>.lock`` and ``.<name>.rank.lock``. Readers
accept both until :data:`LEGACY_SUPPORT_ENDS`; new agents are always created in layout 2, and
``agentctl migrate-layout`` (also run automatically by commands that write) moves the rest.

The rules, shared by every agentctl edition:

* An agent lives in exactly one layout; a name with a directory in both is refused.
* Locks follow the directory: a layout-1 agent is locked where older builds lock it, so old and
  new builds still exclude each other; a caller re-locates the agent after taking its lock. The
  headless-viewer lock is newer than layout 1 and has no layout-1 form, so it is always in
  ``locks/``, for a layout-1 agent too.
* ``agents/agent.json`` holds a JSON string, which every layout-1 build refuses as an unreadable
  record of an agent named ``agents``, and ``.renames/upgrade-agentctl-registry-layout-2``, which
  such a build refuses as an unexpected rename-journal entry before it starts, adopts, or loads
  any agent: old builds fail closed instead of misreading the registry.
* Migration moves one agent at a time by one no-replace rename, holding the agent's old and new
  lifecycle locks and the identity lock. An agent another process uses, whose record names paths
  inside its directory, or whose lock is busy, stays where it is. The lock files inside the
  agent's directory are taken without waiting and held through the rename (#2636), so whether
  one is held never depends on reading ``/proc/locks``, and no one takes one mid-move.
"""
from __future__ import annotations

import fcntl
import json
import os
import re
import stat
import tempfile
import time
from collections.abc import Callable, Mapping
from pathlib import Path

from agentctl import agent
from agentctl.errors import AgentDeliveryError

AGENTS = "agents"
LOCKS = "locks"
TRIPWIRE = "agent.json"
TRIPWIRE_TEXT = (
    "agentctl registry layout 2: each agent lives in agents/<name>/ and its locks in locks/. "
    "This file is not an agent; it makes agentctl builds older than layout 2 refuse this "
    "registry instead of misreading it. Upgrade agentctl."
)
RENAMES_TRIPWIRE = "upgrade-agentctl-registry-layout-2"
RENAMES_TRIPWIRE_TEXT = (
    "This registry uses agentctl registry layout 2. agentctl builds older than layout 2 stop at "
    "this file; upgrade agentctl. Readers of rename journals skip it.\n"
)
#: The directory holding the registry's chat bridges, one entry each.
BRIDGES = "bridges"
#: The directory holding rename aliases, one ``aliases/<old>.json`` per kept old
#: name (#1777 agentctl-rename-keep-alias), a collection of its own.
ALIASES = "aliases"
#: Every known registry directory, one list shared with the Rust edition:
#: migration, listing and doctor all refuse these as agent names. ``restore``
#: and ``restore-reports`` joined after an older migration moved the former
#: into ``agents/`` as if it were an agent.
RESERVED_NAMES = ("archive", AGENTS, LOCKS, BRIDGES, ALIASES, "turnover-pins", "restore", "restore-reports", "lean-settings")
#: Registry-wide ``.<stem>.lock`` files that are fixed items, not agents' layout-1 locks.
#: ``chat_binding`` holds an underscore no agent name may, so it can never be a
#: layout-1 agent's lock; ``.chat-binding.lock`` is that agent's.
FIXED_LOCK_STEMS = ("identity", "coordinator", "restore", "chat_binding")
LEGACY_SUPPORT_ENDS = "2026-11-26"
REMOVAL_ISSUE = "#597 registry-old-layout-removal"
AUTO_MIGRATE_VARIABLE = "AGENTCTL_LAYOUT_AUTO_MIGRATE"
CURRENT = "current"
LEGACY = "legacy"

_NAME = re.compile(r"[a-z][a-z0-9-]{0,31}\Z")


def is_agent_name(value: str) -> bool:
    """An agent name of the shared on-disk formats that no registry directory reserves."""
    return bool(_NAME.fullmatch(value)) and value not in RESERVED_NAMES


def agents_directory(registry: Path) -> Path:
    """``REGISTRY/agents``, the directory holding one subdirectory per agent."""
    return registry / AGENTS


def locks_directory(registry: Path) -> Path:
    """``REGISTRY/locks``, the directory holding the agents' lifecycle locks."""
    return registry / LOCKS


def aliases_directory(registry: Path) -> Path:
    """``REGISTRY/aliases``, the directory holding rename alias records."""
    return registry / ALIASES


def alias_path(registry: Path, name: str) -> Path:
    """The alias record for old name ``name``: ``REGISTRY/aliases/<name>.json``."""
    return aliases_directory(registry) / f"{name}.json"


def current_directory(registry: Path, name: str) -> Path:
    """An agent's directory in layout 2, whether or not it exists."""
    return registry / AGENTS / name


def legacy_directory(registry: Path, name: str) -> Path:
    """An agent's directory in layout 1, whether or not it exists."""
    return registry / name


def directory_at(registry: Path, name: str, location: str) -> Path:
    """The directory of agent ``name`` at ``location``: layout 2 or layout 1."""
    return current_directory(registry, name) if location == CURRENT else legacy_directory(registry, name)


def _present(path: Path) -> bool:
    try:
        os.stat(path, follow_symlinks=False)
    except FileNotFoundError:
        return False
    except OSError as exc:
        raise AgentDeliveryError(f"cannot inspect agent directory {path}: {exc}") from exc
    return True


def _stray(legacy: Path) -> bool:
    """A layout-1 directory with no record: what an older program writing into an agent's queue by
    path leaves after a migration. Beside a layout-2 agent it is not an agent."""
    try:
        metadata = os.stat(legacy, follow_symlinks=False)
    except FileNotFoundError:
        return False
    except OSError as exc:
        raise AgentDeliveryError(f"cannot inspect agent directory {legacy}: {exc}") from exc
    return stat.S_ISDIR(metadata.st_mode) and not _present(legacy / "agent.json")


def locate(registry: Path, name: str) -> str:
    """Layout 1 when anything is at ``REGISTRY/<name>``, otherwise layout 2 (where new agents go).

    A name with an agent in both layouts is refused; a layout-1 stray beside a layout-2 agent is
    ignored.
    """
    if name in RESERVED_NAMES:
        raise AgentDeliveryError(f"'{name}' is reserved and cannot name an agent")
    legacy = legacy_directory(registry, name)
    current = current_directory(registry, name)
    legacy_present, current_present = _present(legacy), _present(current)
    if legacy_present and current_present and _stray(legacy):
        return CURRENT
    if legacy_present and current_present:
        raise AgentDeliveryError(
            f"agent '{name}' has a directory in both registry layouts, {legacy} and {current}; "
            "an agentctl build older than layout 2 probably created the first after the second "
            "was migrated. Keep the one you want and move the other aside "
            "(see `agentctl migrate-layout --help`)"
        )
    return LEGACY if legacy_present else CURRENT


def directory(registry: Path, name: str) -> Path:
    """Agent ``name``'s directory in whichever layout holds it (see :func:`locate`)."""
    return directory_at(registry, name, locate(registry, name))


def lock_paths(registry: Path, name: str, location: str) -> tuple[Path, Path]:
    """The lifecycle lock and rank lock of agent ``name`` at ``location``."""
    if location == CURRENT:
        locks = locks_directory(registry)
        return locks / f"{name}.lock", locks / f"{name}.rank.lock"
    return registry / f".{name}.lock", registry / f".{name}.rank.lock"


def _entries(path: Path) -> list[str]:
    try:
        return os.listdir(path)
    except FileNotFoundError:
        return []
    except OSError as exc:
        raise AgentDeliveryError(f"cannot list {path}: {exc}") from exc


def legacy_names(registry: Path) -> list[str]:
    """Agent names with an entry in layout 1, sorted."""
    return sorted(name for name in _entries(registry) if is_agent_name(name))


def current_names(registry: Path) -> list[str]:
    """Agent names with an entry in layout 2, sorted."""
    return sorted(name for name in _entries(agents_directory(registry)) if is_agent_name(name))


def stray_names(registry: Path) -> list[str]:
    """Names whose layout-1 entry is a stray beside a layout-2 agent, sorted."""
    current = set(current_names(registry))
    return [name for name in legacy_names(registry)
            if name in current and _stray(legacy_directory(registry, name))]


def record_directories(registry: Path, name: str) -> list[Path]:
    """Every directory holding ``agent.json`` under ``name``, layout 2 first: two for a conflict."""
    return [directory for directory in (current_directory(registry, name), legacy_directory(registry, name))
            if _present(directory / "agent.json")]


def names(registry: Path) -> list[str]:
    """Every agent name in either layout, sorted, each once."""
    return sorted(set(legacy_names(registry)) | set(current_names(registry)))


def legacy_lock_files(registry: Path) -> list[tuple[str, Path]]:
    """``(agent, path)`` of every layout-1 lock file left in the top level, sorted by path."""
    found = []
    for entry in _entries(registry):
        if not (entry.startswith(".") and entry.endswith(".lock")):
            continue
        stem = entry[1:-len(".lock")]
        rank = stem.endswith(".rank")
        agent_name = stem[:-len(".rank")] if rank else stem
        if is_agent_name(agent_name) and (rank or agent_name not in FIXED_LOCK_STEMS):
            found.append((agent_name, registry / entry))
    return sorted(found, key=lambda item: str(item[1]))


def is_tripwire(path: Path) -> bool:
    """Whether ``path`` holds a JSON string, as the layout tripwire does."""
    try:
        return isinstance(json.loads(path.read_bytes()), str)
    except (OSError, ValueError):
        return False


def _create_private_directory(path: Path, purpose: str) -> None:
    try:
        os.mkdir(path, 0o700)
    except FileExistsError:
        pass
    except OSError as exc:
        raise AgentDeliveryError(f"cannot prepare {purpose} {path}: {exc}") from exc
    agent._validate_private_directory(str(path), purpose, tighten=True)


def _create_noreplace(path: Path, text: str) -> None:
    temporary = ""
    try:
        with tempfile.NamedTemporaryFile(
            "w", encoding="utf-8", dir=path.parent, prefix=".message.", delete=False
        ) as handle:
            temporary = handle.name
            os.fchmod(handle.fileno(), 0o600)
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        try:
            os.link(temporary, path)
        except FileExistsError:
            return
        agent._fsync_dir(str(path.parent))
    except OSError as exc:
        raise AgentDeliveryError(f"cannot create registry layout tripwire {path}: {exc}") from exc
    finally:
        if temporary:
            try:
                os.unlink(temporary)
            except FileNotFoundError:
                pass


def prepare(registry: Path) -> None:
    """Create ``agents/``, ``locks/`` and both tripwires, whichever are missing."""
    registry.mkdir(mode=0o700, parents=True, exist_ok=True)
    agent._validate_private_directory(str(registry), "agent registry", tighten=True)
    # Builds before layout 2 allowed agents named `agents` and `locks`; such an agent's directory
    # is no place for a collection.
    for collection, record in ((AGENTS, agents_directory(registry) / TRIPWIRE),
                               (LOCKS, locks_directory(registry) / "agent.json")):
        if _present(record) and (collection == LOCKS or not is_tripwire(record)):
            raise AgentDeliveryError(
                f"{registry / collection} is the directory of a layout-1 agent named '{collection}', "
                "which layout 2 reserves; rename it with an older agentctl first"
            )
    agents = agents_directory(registry)
    _create_private_directory(agents, "agent directory collection")
    tripwire = agents / TRIPWIRE
    try:
        metadata = os.stat(tripwire, follow_symlinks=False)
    except FileNotFoundError:
        _create_noreplace(tripwire, json.dumps(TRIPWIRE_TEXT) + "\n")
    else:
        if not stat.S_ISREG(metadata.st_mode):
            raise AgentDeliveryError(f"unsafe registry layout tripwire: {tripwire}")
    renames = registry / ".renames"
    _create_private_directory(renames, "rename journal directory")
    if not os.path.lexists(renames / RENAMES_TRIPWIRE):
        _create_noreplace(renames / RENAMES_TRIPWIRE, RENAMES_TRIPWIRE_TEXT)
    _create_private_directory(locks_directory(registry), "agent lock collection")
    _create_private_directory(aliases_directory(registry), "agent alias collection")


def prepare_locks(registry: Path) -> None:
    """Create ``REGISTRY/locks`` (mode 0700) if it is missing."""
    _create_private_directory(locks_directory(registry), "agent lock collection")


def lock_still_current(registry: Path, name: str, location: str, descriptor: int, path: Path) -> bool:
    """Whether the lock just taken still guards the agent: not after a migration moved it."""
    if locate(registry, name) != location:
        return False
    held = os.fstat(descriptor)
    try:
        named = os.stat(path, follow_symlinks=False)
    except FileNotFoundError:
        return False
    return (named.st_dev, named.st_ino) == (held.st_dev, held.st_ino)


def _lock_within(descriptor: int, wait: float) -> bool:
    deadline = time.monotonic() + wait
    while True:
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return True
        except BlockingIOError:
            if time.monotonic() >= deadline:
                return False
            time.sleep(0.02)


def _comm(pid: int) -> str:
    """The process name (``/proc/PID/comm``, at most 15 bytes): a report names
    a process by pid and comm, never by its raw command line (#2217)."""
    try:
        raw = Path(f"/proc/{pid}/comm").read_bytes()
    except OSError:
        return ""
    return raw.rstrip(b"\r\n").decode(errors="replace")[:15]


def _working_inside(directory: Path) -> dict[str, object] | None:
    """A process other than this one working inside ``directory``. Only working directories are
    read: listing every process's open files costs seconds on a busy host, and the lock files in
    the directory cover the programs that keep it open."""
    try:
        canonical = os.path.realpath(directory, strict=True)
        processes = os.listdir("/proc")
    except OSError:
        return None
    own = str(os.getpid())
    for pid in processes:
        if pid == own or not pid.isdigit():
            continue
        try:
            cwd = os.readlink(f"/proc/{pid}/cwd")
        except OSError:
            continue
        if cwd == canonical or cwd.startswith(canonical + "/"):
            return {"pid": int(pid), "comm": _comm(int(pid))}
    return None


def _flock_holder(path: Path) -> int | None:
    """The process holding a ``flock`` on ``path``, from ``/proc/locks``."""
    try:
        metadata = os.stat(path)
        text = Path("/proc/locks").read_text(encoding="ascii", errors="replace")
    except OSError:
        return None
    for line in text.splitlines():
        fields = line.split()
        if len(fields) < 6 or fields[1] != "FLOCK" or fields[1] == "->":
            continue
        place = fields[5].split(":")
        if len(place) != 3 or not place[2].isdigit() or int(place[2]) != metadata.st_ino:
            continue
        pid = int(fields[4])
        # /proc/locks may print another device for some filesystems; accept a holder there only
        # when it has the file itself open.
        if (int(place[0], 16), int(place[1], 16)) == (os.major(metadata.st_dev), os.minor(metadata.st_dev)):
            return pid
        try:
            for descriptor in os.listdir(f"/proc/{pid}/fd"):
                opened = os.stat(f"/proc/{pid}/fd/{descriptor}")
                if (opened.st_dev, opened.st_ino) == (metadata.st_dev, metadata.st_ino):
                    return pid
        except OSError:
            continue
    return None


# The lock files a starter creates while it holds no other lock in the agent directory: a
# headless wrapper's, and the queue's own (the queue's only when its directory exists). The
# migration creates them ahead (#2636), so a starter that comes mid-move opens the lock the
# migration holds and is refused, where a lock file it created after the listing would slip
# through. Every other lock file in the directory, an item's claim lock, is created only under
# the queue's delivery lock.
_STARTER_LOCKS = ("headless.lock",)
_QUEUE_LOCKS = (".delivery.lock", ".binding.lock")
# Passes over the agent directory's lock files before the migration gives up on an agent whose
# lock files keep appearing.
_LISTING_PASSES = 4


def _is_real_directory(path: Path) -> bool:
    """Whether ``path`` is a directory, not a symlink to one; False when it is gone. Any other
    error is raised: a directory that cannot be inspected must not read as absent."""
    try:
        return stat.S_ISDIR(os.lstat(path).st_mode)
    except FileNotFoundError:
        return False


def _listing(directory: Path, *, gone_ok: bool) -> list[Path]:
    """The entries of ``directory``. Any error is raised, except, with ``gone_ok``, a directory
    that is gone: an unreadable listing must never read as "no lock files" (#2636)."""
    try:
        return list(directory.iterdir())
    except FileNotFoundError:
        if gone_ok:
            return []
        raise


def _lock_files_inside(directory: Path) -> list[Path]:
    """The lock files in the agent directory, sorted: every ``*.lock`` at its top level and one
    level down (a headless wrapper's ``headless.lock``, a drain's ``queue/.delivery.lock``), and
    the claim lock of each item a drain is delivering (``queue/inflight/*.claim``). A symlinked
    subdirectory is not descended (its lock files would live outside the agent directory).

    Raises OSError when the agent directory, a subdirectory or ``queue/inflight`` cannot be listed
    or an entry cannot be inspected; an entry or subdirectory that went away meanwhile is
    skipped."""
    candidates: list[Path] = []
    for entry in _listing(directory, gone_ok=False):
        if _is_real_directory(entry):
            candidates.extend(_listing(entry, gone_ok=True))
        else:
            candidates.append(entry)
    locks = [path for path in candidates if path.suffix == ".lock"]
    inflight = directory / "queue" / "inflight"
    if _is_real_directory(inflight):
        locks.extend(path for path in _listing(inflight, gone_ok=True) if path.suffix == ".claim")
    return sorted(locks)


def _create_starter_locks(directory: Path) -> str | None:
    """Create the lock files a starter would create itself, when missing (see ``_STARTER_LOCKS``);
    why not, if one cannot be."""
    paths = [directory / name for name in _STARTER_LOCKS]
    queue = directory / "queue"
    try:
        if _is_real_directory(queue):
            paths.extend(queue / name for name in _QUEUE_LOCKS)
    except OSError as exc:
        return f"cannot inspect {queue}: {exc}"
    for path in paths:
        try:
            os.close(agent._open_private_lock(str(path), "agent lock file"))
        except AgentDeliveryError as exc:
            return str(exc)
    return None


def _release_locks(descriptors: list[int]) -> None:
    """Unlock each descriptor explicitly, then close it: a lock released by close alone stays
    held until any child another thread forked meanwhile execs (#2604, #2636)."""
    for descriptor in reversed(descriptors):
        try:
            fcntl.flock(descriptor, fcntl.LOCK_UN)
        except OSError:
            pass
        os.close(descriptor)
    descriptors.clear()


def _take_locks_inside(directory: Path, taken: list[int], *, moving: bool) -> str | None:
    """Take every lock file in the agent directory without waiting, adding each descriptor to
    ``taken``; the reason the directory is in use when one is held.

    Whether a lock is held is decided by the lock itself (#2636
    agentctl-layout-migration-held-check-fails-open): a read of ``/proc/locks`` can miss a held
    lock's line on a busy host, which made the old check move a wrapper-held agent.
    ``/proc/locks`` only names the holder. The caller keeps ``taken`` across the move, so no one
    can take a lock mid-move, and releases it with :func:`_release_locks`. When ``moving``, the
    starters' lock files are created first (a report writes nothing); any other lock file that
    has gone is skipped, never recreated. The directory is listed again after each pass, until a
    listing finds nothing new."""
    if moving:
        reason = _create_starter_locks(directory)
        if reason is not None:
            return reason
    seen: set[Path] = set()
    for _ in range(_LISTING_PASSES):
        try:
            listed = _lock_files_inside(directory)
        except OSError as exc:
            return f"cannot list its lock files: {exc}"
        fresh = [path for path in listed if path not in seen]
        if not fresh:
            return None
        seen.update(fresh)
        reason = _take_lock_files(directory, fresh, taken)
        if reason is not None:
            return reason
    return "its lock files kept changing while it was checked"


def _take_lock_files(directory: Path, paths: list[Path], taken: list[int]) -> str | None:
    """Take each lock file in ``paths`` without waiting (see :func:`_take_locks_inside`)."""
    for path in paths:
        try:
            descriptor = os.open(path, os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
        except FileNotFoundError:
            continue
        except IsADirectoryError:
            continue
        except OSError as exc:
            return f"cannot open its lock file {path}: {exc}"
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            os.close(descriptor)
            held = path.relative_to(directory)
            pid = _flock_holder(path)
            if pid is None:
                return f"in use: another process holds {held}"
            return f"in use by process {pid} ({_comm(pid)}), which holds {held}"
        except OSError as exc:
            os.close(descriptor)
            return f"cannot lock its lock file {path}: {exc}"
        taken.append(descriptor)
    return None


def _record_names_its_directory(path: Path) -> str | None:
    try:
        text = (path / "agent.json").read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return None
    spellings = [str(path)]
    try:
        spellings.append(os.path.realpath(path, strict=True))
    except OSError:
        pass
    if any(f"{spelling}/" in text or f'{spelling}"' in text for spelling in spellings):
        return ("its record names paths inside its directory (a turn runner's runtime home); "
                "retire or restart it to move it")
    return None


def _unmovable(path: Path, taken: list[int] | None = None) -> str | None:
    """Why the agent directory at ``path`` cannot move now, or None. Its lock files are taken
    (#2636): into ``taken`` when the caller holds them across the move, else released before
    this returns, so a report takes the same view as a move."""
    user = _working_inside(path)
    if user is not None:
        return f"in use by process {user['pid']} ({user['comm']})"
    held: list[int] = [] if taken is None else taken
    try:
        reason = _take_locks_inside(path, held, moving=taken is not None)
        if reason is not None:
            _release_locks(held)
            return reason
        return _record_names_its_directory(path)
    finally:
        if taken is None:
            _release_locks(held)


def _is_fixed_lock(path: Path) -> bool:
    name = path.name
    return name.startswith(".") and name.endswith(".lock") and name[1:-len(".lock")] in FIXED_LOCK_STEMS


def _remove_lock_file(path: Path, held: int | None) -> bool | str:
    """True when removed, False when already gone, or why it was kept."""
    opened = -1
    try:
        if held is None:
            if not path.exists():
                return False
            try:
                opened = agent._open_private_lock(str(path), "layout-1 lock file")
            except AgentDeliveryError as exc:
                return str(exc)
            try:
                fcntl.flock(opened, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return "held by another process"
        try:
            os.unlink(path)
        except FileNotFoundError:
            return False
        except OSError as exc:
            return str(exc)
        return True
    finally:
        if opened >= 0:
            os.close(opened)


def _open_directory(path: Path) -> int:
    try:
        return os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except OSError as exc:
        raise AgentDeliveryError(f"cannot open {path}: {exc}") from exc


def _move_agent(registry: Path, name: str, wait: float,
                removed: list[str], kept: list[dict[str, object]]) -> str | None:
    from agentctl.subagents import _rename_directory_noreplace_at

    legacy = legacy_directory(registry, name)
    # Belt to _legacy_agents' braces: never move a directory that is not
    # positively an agent, whatever a future caller hands us.
    if not (legacy / "agent.json").is_file():
        return "no agent record; not positively identified as a legacy agent directory"
    legacy_lock_path, legacy_rank_path = lock_paths(registry, name, LEGACY)
    current_lock_path, _ = lock_paths(registry, name, CURRENT)
    descriptors: list[int] = []
    # The agent directory's own lock files, held from the in-use check until the move is done.
    inside: list[int] = []
    try:
        legacy_lock = agent._open_private_lock(str(legacy_lock_path), "agent lifecycle lock")
        descriptors.append(legacy_lock)
        if not _lock_within(legacy_lock, wait):
            return "its lifecycle lock is busy"
        current_lock = agent._open_private_lock(str(current_lock_path), "agent lifecycle lock")
        descriptors.append(current_lock)
        if not _lock_within(current_lock, wait):
            return "its lifecycle lock is busy"
        # Layout 1 gave an agent named `identity` the registry identity lock as its own lock,
        # which this process already holds.
        if legacy_lock_path != registry / ".identity.lock":
            identity = agent._open_private_lock(str(registry / ".identity.lock"), "agent identity lock")
            descriptors.append(identity)
            if not _lock_within(identity, wait):
                return "the registry identity lock is busy"
        try:
            metadata = os.stat(legacy, follow_symlinks=False)
        except FileNotFoundError:
            return "it disappeared before it could be moved"
        if not stat.S_ISDIR(metadata.st_mode):
            return "it is not a directory"
        try:
            agent._validate_private_directory(str(legacy), "agent directory")
        except AgentDeliveryError as exc:
            return str(exc)
        reason = _unmovable(legacy, inside)
        if reason is not None:
            return reason
        current = current_directory(registry, name)
        if _present(current):
            return f"{current} already exists; keep one of the two directories"
        source = _open_directory(registry)
        descriptors.append(source)
        destination = _open_directory(agents_directory(registry))
        descriptors.append(destination)
        try:
            _rename_directory_noreplace_at(source, name, destination, name)
        except AgentDeliveryError as exc:
            raise AgentDeliveryError(f"cannot move agent directory {legacy} to {current}: {exc}") from exc
        os.fsync(destination)
        os.fsync(source)
        for path, held in ((legacy_rank_path, None), (legacy_lock_path, legacy_lock)):
            if _is_fixed_lock(path):
                continue
            outcome = _remove_lock_file(path, held)
            if outcome is True:
                removed.append(str(path))
            elif isinstance(outcome, str):
                kept.append({"path": str(path), "reason": outcome})
        return None
    finally:
        # The agent's own lock files first, then the lifecycle and identity locks, each unlocked
        # before it closes (the directory descriptors hold no lock; unlocking them is a no-op).
        _release_locks(inside)
        _release_locks(descriptors)


def _layout_of(legacy: int, current: int, legacy_locks: int) -> str:
    old, new = legacy > 0 or legacy_locks > 0, current > 0
    return {(False, False): "empty", (True, False): "1", (False, True): "2"}.get((old, new), "mixed")


def _legacy_agents(registry: Path) -> tuple[list[str], list[str]]:
    """The layout-1 names that are agents, and the strays, both sorted.

    Only a directory holding an agent record is positively an agent. A
    recordless top-level directory is a stray — reported, never moved —
    whether or not a layout-2 agent shares its name, so an unknown
    directory a newer build created can never be swept into ``agents/``.
    """
    strays = stray_names(registry)
    agents: list[str] = []
    for name in legacy_names(registry):
        if name in strays:
            continue
        if (legacy_directory(registry, name) / "agent.json").is_file():
            agents.append(name)
        else:
            strays.append(name)
    return agents, sorted(strays)



def nested_agents_registry(registry: Path) -> Path | None:
    """The layout-2 registry this path nests inside, if it is that registry\'s ``agents/`` dir.

    Pointing a registry at ``REGISTRY/agents`` makes every agent look like a
    layout-1 agent of a registry rooted there, so a migration would move each
    agent into ``agents/agents/<name>`` and empty the real registry. Refuse:
    the parent is a registry when it holds the layout sentinel, the renames
    tripwire, or the fixed registry files.
    """
    if registry.name != AGENTS:
        return None
    parent = registry.parent
    markers = (parent / AGENTS / TRIPWIRE, parent / ".renames" / RENAMES_TRIPWIRE,
               parent / "profiles.json", parent / "coordinator.json")
    return parent if any(marker.exists() for marker in markers) else None


def migrate(registry: Path, *, apply: bool, wait: float) -> dict[str, object]:
    """Move every idle layout-1 agent to layout 2; without ``apply``, only report. Idempotent.

    The report holds ``moved`` (``would_move``), ``left``, ``conflicts``,
    ``strays``, ``removed_lock_files`` (``would_remove_lock_files``), ``kept_lock_files``.
    """
    moved_key, removed_key = ("moved", "removed_lock_files") if apply else ("would_move", "would_remove_lock_files")
    report: dict[str, object] = {
        "registry": str(registry), "apply": apply,
        "legacy_support_ends": LEGACY_SUPPORT_ENDS, "removal_issue": REMOVAL_ISSUE,
    }
    nested = nested_agents_registry(registry)
    if nested is not None:
        raise AgentDeliveryError(
            f"{registry} is the agents/ subdirectory of the registry at {nested}; "
            "refusing to migrate a registry nested inside another registry")
    if not registry.exists():
        report.update({"layout_before": "empty", "layout": "empty", moved_key: [], "left": [],
                       "conflicts": [], "strays": [], removed_key: 0, "kept_lock_files": []})
        return report
    agent._validate_private_directory(str(registry), "agent registry")
    legacy, strays = _legacy_agents(registry)
    current = current_names(registry)
    legacy_locks = legacy_lock_files(registry)
    layout_before = _layout_of(len(legacy), len(current), len(legacy_locks))
    conflicts = [name for name in legacy if name in current]
    candidates = [name for name in legacy if name not in conflicts]
    moved: list[str] = []
    left: list[dict[str, object]] = []
    removed: list[str] = []
    kept: list[dict[str, object]] = []
    if apply:
        if candidates or current:
            prepare(registry)
        for name in candidates:
            # One agent's failure leaves that agent where it is, not the rest.
            try:
                reason = _move_agent(registry, name, wait, removed, kept)
            except (AgentDeliveryError, OSError) as exc:
                reason = str(exc)
            if reason is None:
                moved.append(name)
            else:
                left.append({"name": name, "reason": reason})
        for agent_name, path in legacy_lock_files(registry):
            try:
                still_legacy = locate(registry, agent_name) == LEGACY
            except AgentDeliveryError:
                still_legacy = False
            if still_legacy or agent_name in conflicts:
                continue
            outcome = _remove_lock_file(path, None)
            if outcome is True:
                removed.append(str(path))
            elif isinstance(outcome, str):
                kept.append({"path": str(path), "reason": outcome})
        report["layout"] = _layout_of(len(_legacy_agents(registry)[0]), len(current_names(registry)),
                                      len(legacy_lock_files(registry)))
        report[removed_key] = len(removed)
    else:
        for name in candidates:
            reason = _unmovable(legacy_directory(registry, name))
            if reason is None:
                moved.append(name)
            else:
                left.append({"name": name, "reason": reason})
        report["layout"] = layout_before
        report[removed_key] = sum(1 for _, path in legacy_locks if not _is_fixed_lock(path))
    report.update({"layout_before": layout_before, moved_key: moved, "left": left,
                   "conflicts": conflicts, "strays": strays, "kept_lock_files": kept})
    return report


def notice(report: Mapping[str, object]) -> str | None:
    """The one-line notice for an automatic migration, or None when nothing moved."""

    def listed(key: str) -> list[str]:
        values = report.get(key)
        if not isinstance(values, list):
            return []
        return [value if isinstance(value, str) else str(value.get("name")) for value in values
                if isinstance(value, (str, dict))]

    moved, left, conflicts = listed("moved"), listed("left"), listed("conflicts")
    if not moved:
        return None
    parts = [f"moved {len(moved)} agent(s) to {report['registry']}/agents/ ({', '.join(moved)})"]
    if left:
        parts.append(f"left {len(left)} in the old layout for now, in use or locked ({', '.join(left)})")
    if conflicts:
        parts.append(f"found {len(conflicts)} in both layouts, which needs a person ({', '.join(conflicts)})")
    return (f"agentctl: registry layout 2 (#593 registry-agents-subdir): {'; '.join(parts)}. "
            "Older agentctl builds cannot use this registry; the old layout stays readable until "
            f"{LEGACY_SUPPORT_ENDS}. See `agentctl migrate-layout --help`.")


def auto_migrate(registry: Path, environment: Callable[[str], str | None] = os.environ.get) -> str | None:
    """Before a command that writes: move idle layout-1 agents without waiting; never fails."""
    value = environment(AUTO_MIGRATE_VARIABLE)
    if value is not None and value.strip().lower() in ("0", "false", "no", "off"):
        return None
    if not registry.is_dir():
        return None
    try:
        if not _legacy_agents(registry)[0] and not legacy_lock_files(registry):
            return None
        report = migrate(registry, apply=True, wait=0.0)
    except (AgentDeliveryError, OSError) as exc:
        return (f"agentctl: could not move {registry} to registry layout 2 ({exc}); run "
                "`agentctl migrate-layout` to see why")
    return notice(report)


__all__ = [
    "AGENTS", "AUTO_MIGRATE_VARIABLE", "CURRENT", "FIXED_LOCK_STEMS", "LEGACY", "LEGACY_SUPPORT_ENDS",
    "ALIASES", "BRIDGES", "LOCKS", "REMOVAL_ISSUE", "RENAMES_TRIPWIRE", "RENAMES_TRIPWIRE_TEXT", "RESERVED_NAMES", "TRIPWIRE", "TRIPWIRE_TEXT", "agents_directory", "alias_path", "aliases_directory",
    "auto_migrate", "current_directory", "current_names", "directory", "directory_at", "is_agent_name",
    "is_tripwire", "legacy_directory", "nested_agents_registry", "legacy_lock_files", "legacy_names", "locate", "lock_paths",
    "lock_still_current", "locks_directory", "migrate", "names", "notice", "prepare", "prepare_locks", "record_directories", "stray_names",
]
