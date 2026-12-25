"""One load-quarantine implementation for every pytest source tree.

Issue #3444 quarantine-expiry-ignored. Cases marked ``load_quarantine``
failed in gates under host load and passed solo, so the conftests under
``py/tests`` and ``py/wrkslots/tests`` exclude them by default and name
them in the terminal summary. A case carrying
``load_quarantine(issue=..., expires=YYYY-MM-DD)`` runs again after that
date, which is what keeps a quarantine temporary.

The two conftests used to implement this separately, and only the wrkslots
copy read ``expires``. Once pytest has loaded a conftest, its hooks apply
to the whole session, so a mixed session deselected what the first copy
had kept while the summary still said the case ran again. Both copies
also stored their list in the same config attribute, so each summary
block printed the other hook's deselections as its own.

Each conftest therefore registers only its own facts here -- its tree, its
opt-in variable, its summary heading and any extra cases it quarantines
for the session -- and this plugin makes the decision once. An item
belongs to the source whose tree holds it; an item outside every tree
belongs to the general ``py/tests`` source when that conftest is loaded,
and to the only source otherwise. That keeps each opt-in restoring its
own cases in a mixed session, which neither old hook managed, and gives
every source one quarantined list and one expired list.

The summary is checked against the collection the session actually kept.
An expired case appears under "run again" only when it's still there at
session finish -- collection finish is too early, since a hook there or
in the run loop can still delete it -- so the shard that doesn't hold it
claims nothing. A foreign tree collected alone loads no conftest at all,
so nothing enforces a quarantine there; that limit stands.
Selection the runner asked for explains an absence: pytest's own
``-k``/``-m``/``--deselect`` filtering, and the shard partition, which
``scripts/run_pytest_shard.py`` records on the config before it
deselects. Anything else that removes an expired case is a named runner
fault and fails the session, rather than a quiet deselection nobody
notices until they read a timing inventory against the file.
"""

from __future__ import annotations

import datetime as dt
import inspect
import os
import re
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from types import FrameType

import pytest


@dataclass(frozen=True)
class Source:
    """One test tree's quarantine facts, registered by its conftest.

    ``also_quarantine`` covers cases excluded for this session alone
    rather than for load, such as the cases that need the git stand-in
    while it's off. Every registered predicate applies to every item,
    because session safety doesn't stop at a tree boundary, and it wins
    over expiry: a case whose quarantine lapsed still can't run safely
    without the stand-in. ``fallback`` marks the source that owns items
    outside every registered tree.
    """

    name: str
    root: Path
    opt_in_env: str
    quarantined_heading: str
    fallback: bool = False
    also_quarantine: Callable[[pytest.Item], bool] | None = None


@dataclass(frozen=True)
class _Expired:
    nodeid: str
    expires: str
    issue: str


@dataclass
class _SourceState:
    source: Source
    quarantined: list[str] = field(default_factory=list)
    expired: list[_Expired] = field(default_factory=list)


@dataclass(frozen=True)
class _Fault:
    source: str
    case: _Expired
    reason: str


#: Where ``scripts/run_pytest_shard.py`` records the nodeids its partition
#: gave to other shards. The shard plugin can't import this module (it
#: runs as a script from ``scripts/``, with no ``py/`` on its path), so
#: the two sides agree on the attribute name instead, and a test drives
#: the real shard runner to keep them in step.
SHARD_DESELECTED_ATTR = "_pytest_shard_deselected_nodeids"

_PLUGIN_KEY: pytest.StashKey[LoadQuarantinePlugin] = pytest.StashKey()


def register(config: pytest.Config, source: Source) -> None:
    """Register one conftest's source, installing the plugin on first use.

    Conftests call this from ``pytest_configure``, which pytest runs for
    every loaded conftest before collection modifies items, so the plugin
    knows every source in the session when it decides -- including a
    session that collects both trees.
    """

    plugin = config.stash.get(_PLUGIN_KEY, None)
    if plugin is None:
        plugin = LoadQuarantinePlugin(config)
        config.stash[_PLUGIN_KEY] = plugin
        config.pluginmanager.register(plugin, name="load-quarantine")
    plugin.sources[source.name] = _SourceState(source)


def _deselection_caller() -> str:
    """The module that called ``pytest_deselected``, for attribution.

    The hook itself carries only the items, while the distinction that
    matters is who removed them: pytest's own selection filtering lives
    under ``_pytest``, and everything else removing an expired case is
    the fault #3444 asks the summary to name. Pluggy's dispatch frames
    and this module's own frames stand between the caller and here.
    """

    frame: FrameType | None = inspect.currentframe()
    try:
        while frame is not None:
            module = frame.f_globals.get("__name__")
            if isinstance(module, str) and not (
                module == __name__ or module == "pluggy" or module.startswith("pluggy.")
            ):
                return module
            frame = frame.f_back
    finally:
        del frame
    return "an unnamed caller"


_MARKER_KEYWORDS = frozenset({"issue", "expires", "reason"})


def _validated_marker(item: pytest.Item) -> tuple[str | None, str | None]:
    """The marker's ``expires`` and ``issue``, refusing a typo by name.

    A misspelled keyword used to leave the case quarantined forever
    under a tidy summary line, which is the original invisible-coverage
    failure with a smaller cause, so anything this implementation
    doesn't understand is a usage error naming the case. Validation runs
    before every opt-in, or a leaked one would hide a broken marker from
    the one session that ran it.
    """

    marker = item.get_closest_marker("load_quarantine")
    if marker is None:
        return None, None
    def refuse(what: str) -> pytest.UsageError:
        return pytest.UsageError(f"{item.nodeid}: load_quarantine {what}")

    if marker.args:
        raise refuse(f"takes no positional arguments, got {marker.args!r}")
    unknown = sorted(set(marker.kwargs) - _MARKER_KEYWORDS)
    if unknown:
        raise refuse(
            f"doesn't know {', '.join(unknown)}; it takes issue, expires and reason"
        )
    for name, value in marker.kwargs.items():
        if not isinstance(value, str) or not value:
            raise refuse(f"{name} must be a nonempty string, got {value!r}")
    expires = marker.kwargs.get("expires")
    issue = marker.kwargs.get("issue")
    if expires is not None:
        try:
            dt.date.fromisoformat(expires)
        except ValueError:
            raise refuse(f"expires isn't a YYYY-MM-DD date: {expires!r}") from None
        if issue is None:
            raise refuse("with expires needs an issue, so the summary can name it")
    return expires, issue


class LoadQuarantinePlugin:
    """Exclude load-quarantined cases by default, once, for every source."""

    def __init__(self, config: pytest.Config) -> None:
        self.config = config
        self.sources: dict[str, _SourceState] = {}
        self._decided = False
        self._owners: dict[Path, _SourceState] = {}
        self._final_nodeids: set[str] | None = None
        self._selected_away: set[str] = set()
        self._removed_by: dict[str, str] = {}
        self._faults: list[_Fault] = []

    def _owner(self, item: pytest.Item) -> _SourceState:
        directory = Path(item.path).parent
        known = self._owners.get(directory)
        if known is not None:
            return known
        resolved = directory.resolve()
        states = list(self.sources.values())
        owner = next(
            (state for state in states if resolved.is_relative_to(state.source.root)),
            None,
        )
        if owner is None:
            owner = next((state for state in states if state.source.fallback), states[0])
        self._owners[directory] = owner
        return owner

    @pytest.hookimpl(tryfirst=True)
    def pytest_collection_modifyitems(
        self, config: pytest.Config, items: list[pytest.Item]
    ) -> None:
        """Exclude quarantined cases before any other selection runs.

        This runs before the shard plugin partitions the collection, so
        shards stay disjoint and complete over the cases that remain. A
        mark expression that names the marker as a whole word --
        ``load_quarantine`` or ``not load_quarantine``, not a longer name
        holding it -- only stops this plugin excluding load-marked cases,
        since pytest's own filtering then decides their fate; session
        safety keeps applying to cases that don't carry the marker, which
        a negated expression used to let through.
        """

        if self._decided or not self.sources:
            return
        self._decided = True
        markexpr = config.getoption("markexpr", default="") or ""
        names_marker = re.search(r"\bload_quarantine\b", markexpr) is not None
        predicates = [
            state.source.also_quarantine
            for state in self.sources.values()
            if state.source.also_quarantine is not None
        ]
        kept: list[pytest.Item] = []
        quarantined: list[pytest.Item] = []
        today = dt.date.today()
        for item in items:
            state = self._owner(item)
            expires, issue = _validated_marker(item)
            marker = item.get_closest_marker("load_quarantine")
            expired = expires is not None and today > dt.date.fromisoformat(expires)
            if (
                os.environ.get(state.source.opt_in_env) == "1"
                or (names_marker and marker is not None)
                or (
                    not any(predicate(item) for predicate in predicates)
                    and (expired or marker is None)
                )
            ):
                # An expired case is tracked however it was kept, the
                # opt-ins included, so a rogue removal in such a session
                # still faults. Safety wins over expiry above: a case
                # past its date that needs the stand-in isn't kept, and
                # isn't tracked as kept either.
                if expired:
                    assert expires is not None and issue is not None
                    state.expired.append(_Expired(item.nodeid, expires, issue))
                kept.append(item)
            else:
                state.quarantined.append(item.nodeid)
                quarantined.append(item)
        if quarantined:
            config.hook.pytest_deselected(items=quarantined)
            items[:] = kept

    def pytest_deselected(self, items: Sequence[pytest.Item]) -> None:
        """Attribute every later removal of an expired case.

        The shard partition records its nodeids first, and pytest's own
        filtering is recognised by its module, so what's left is a
        removal no selection asked for.
        """

        expired = {
            case.nodeid for state in self.sources.values() for case in state.expired
        }
        relevant = [item.nodeid for item in items if item.nodeid in expired]
        if not relevant:
            return
        shard = getattr(self.config, SHARD_DESELECTED_ATTR, ())
        caller = _deselection_caller()
        for nodeid in relevant:
            if (nodeid in shard and caller in {"__main__", "run_pytest_shard"}) or (
                caller == "_pytest" or caller.startswith("_pytest.")
            ):
                self._selected_away.add(nodeid)
            else:
                self._removed_by[nodeid] = caller

    def pytest_sessionfinish(self, session: pytest.Session, exitstatus: int) -> None:
        """Judge the summary against what the session actually kept.

        Collection finish is too early for this: pytest runs it before
        anything executes, and a hook there or in the run loop can still
        delete an expired case from ``session.items``, which would leave
        a green run under a banner saying the case ran again. The items
        here still show such a removal, and the terminal summary prints
        after this hook.
        """

        self._final_nodeids = {item.nodeid for item in session.items}
        self._faults = [
            _Fault(
                state.source.name,
                case,
                (
                    f"deselected by {self._removed_by[case.nodeid]}"
                    if case.nodeid in self._removed_by
                    else "removed without a deselection"
                ),
            )
            for state in self.sources.values()
            for case in state.expired
            if case.nodeid not in self._final_nodeids
            and case.nodeid not in self._selected_away
        ]
        if self._faults and int(exitstatus) in (
            int(pytest.ExitCode.OK),
            int(pytest.ExitCode.NO_TESTS_COLLECTED),
        ):
            # A green run that quietly lost an expired case is exactly
            # the gap #3444 found, so the fault fails the session rather
            # than only decorating its summary. An interrupted or
            # internal-error session keeps its own status, since the
            # shard runner and the gate rely on the distinction.
            session.exitstatus = pytest.ExitCode.TESTS_FAILED

    def pytest_terminal_summary(self, terminalreporter: pytest.TerminalReporter) -> None:
        final = self._final_nodeids or set()
        for state in (self.sources[name] for name in sorted(self.sources)):
            expired = [case for case in state.expired if case.nodeid in final]
            if expired:
                terminalreporter.write_sep(
                    "=",
                    f"load quarantines past their expiry run again ({state.source.name})",
                )
                for case in expired:
                    terminalreporter.write_line(
                        f"  expired: {case.nodeid} (expired {case.expires}, {case.issue})"
                    )
            if state.quarantined:
                terminalreporter.write_sep("=", state.source.quarantined_heading)
                for nodeid in state.quarantined:
                    terminalreporter.write_line(f"  quarantined: {nodeid}")
                terminalreporter.write_line(
                    f"  run them with {state.source.opt_in_env}=1 or -m load_quarantine"
                )
        if self._faults:
            terminalreporter.write_sep(
                "=",
                "runner fault: expired load quarantines removed after collection "
                "(#3444 quarantine-expiry-ignored)",
            )
            for fault in self._faults:
                terminalreporter.write_line(
                    f"  runner fault: {fault.case.nodeid} "
                    f"(expired {fault.case.expires}, {fault.case.issue}, {fault.source}) "
                    f"was {fault.reason}; no selection this session asked for explains it"
                )
