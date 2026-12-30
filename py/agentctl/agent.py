"""Durable, serialized messaging for interactive agents hosted by Herdr.

Target identity is supplied by adapters.  This module owns every transport
property: durable FIFO files, idle/done readiness, atomic multiline submission,
working-state confirmation, at-most-once ambiguity quarantine, status, and reading.
"""

from __future__ import annotations

import fcntl
import hashlib
import json
import math
import os
import re
import stat
import tempfile
import threading
import time
import unicodedata
from collections.abc import Callable, Iterator, Sequence
from contextlib import contextmanager, nullcontext
from contextvars import ContextVar
from dataclasses import dataclass, field, replace as _dataclass_replace
from typing import cast

from agentctl.client import AgentPaneInfo, CustomProcessIdentity, HerdrClient, herdr_error_code
from agentctl.errors import (
    AgentDeliveryError,
    AgentPending,
    AgentPossiblySubmitted,
    HerdrUnavailable,
    MisrouteRecovered,
    ProbableMisroute,
    RecipientChanged,
)
from agentctl.prompt_time import retime as _retime_prompt
from agentctl.submission import PromptNotStaged, SubmissionReceipt, withdrawing_unaccepted, working_followup

__all__ = [
    "Target", "QueueResult", "resolve_target", "enqueue", "drain", "send", "status", "read",
    "QUEUE_ERROR_MAX_BYTES", "QUEUE_UPDATE_MAX_BYTES", "QUEUE_ERROR_SIDECAR_MAX_BYTES",
    "queue_artifact_reservation_bytes",
]


@dataclass(frozen=True)
class Target:
    """Identity assertions for one already-running interactive Herdr agent."""

    pane_id: str | None = None
    session_agent: str | None = None
    session_value: str | None = None
    expected_agent: str | None = None
    expected_workspace: str | None = None
    expected_cwd: str | None = None


@dataclass(frozen=True)
class AtomicWritePolicy:
    """Opt-in, same-filesystem single-slot staging for a bounded state owner."""

    directory: str
    max_bytes: int


_ACTIVE_ATOMIC_POLICY: ContextVar[AtomicWritePolicy | None] = ContextVar(
    "agentctl_atomic_write_policy", default=None)


@contextmanager
def atomic_write_policy(policy: AtomicWritePolicy | None) -> Iterator[None]:
    """Apply one optional bounded atomic-staging policy within this context."""
    if policy is not None:
        # Pin relative policies to the entry cwd once, before any lock, mkdir,
        # or parent-directory fsync derives a path from the staging directory.
        policy = AtomicWritePolicy(os.path.abspath(policy.directory), policy.max_bytes)
    token = _ACTIVE_ATOMIC_POLICY.set(policy)
    try:
        yield
    finally:
        _ACTIVE_ATOMIC_POLICY.reset(token)


@dataclass(frozen=True)
class QueueResult:
    """Structured outcome of one durable queue send or drain operation."""

    message_id: str
    delivered: tuple[str, ...]
    quarantined: tuple[str, ...]
    pending: tuple[str, ...]
    blocked: str | None = None
    outcome: str = "delivered"
    #: Pending prompts this send's supersede key set aside untyped (#1156).
    superseded: tuple[str, ...] = ()
    #: Prompts this drain set aside untyped in ``cancelled/`` (a tombstone
    #: named them, or their pending bound passed, #2874). Serialized only
    #: when nonempty, as the Rust edition's ``QueueResult`` does.
    cancelled: tuple[str, ...] = ()
    #: Prompts with no artifact in any queue state (#3091). This
    #: edition runs no wrapper, so its own paths leave it empty; the
    #: shared document still carries it when a result names one.
    unknown: tuple[str, ...] = ()
    #: Prompts in ``delivered`` that this drain didn't type: a filing the
    #: transcript check proved delivered, or one a processed record or
    #: another settlement already answered, so an earlier drain typed it
    #: (#2875). Internal, as in the Rust edition: ``delivered`` already
    #: names them in the document, and the probe loop's merge needs the
    #: split to take a reclassified id back out of an earlier attempt's
    #: quarantine list (#3412 agentctl-muse-settings-notice).
    reclassified: tuple[str, ...] = ()

    def absorb(self, later: QueueResult) -> QueueResult:
        """This result with a later probe of the same drain folded in: what
        either probe settled stays settled, while the later probe decides
        what still waits and why it stopped. Proof can arrive between
        probes, so an item an earlier probe quarantined and this one
        reclassified isn't retained in ``failed/`` any more and that
        earlier copy leaves the list; what the
        later probe itself quarantined stays, duplicate identifier or not.
        The outcome is recomputed rather than kept from either probe, because
        a clean later attempt must not report delivered beside a quarantine
        it didn't clear (#3412)."""
        quarantined = list(self.quarantined)
        for identifier in later.reclassified:
            if identifier in quarantined:
                quarantined.remove(identifier)
        quarantined.extend(later.quarantined)
        unknown = self.unknown + later.unknown
        if unknown:
            outcome = "unknown"
        elif later.blocked is not None or later.pending:
            # Work still queued is never delivered (#3131): a retry that
            # typed one prompt judged nothing about the rest.
            outcome = "pending"
        elif not quarantined:
            outcome = "delivered"
        else:
            outcome = "possibly_submitted"
        return QueueResult(
            later.message_id,
            self.delivered + later.delivered,
            tuple(quarantined),
            later.pending,
            later.blocked,
            outcome,
            superseded=self.superseded + later.superseded,
            cancelled=self.cancelled + later.cancelled,
            unknown=unknown,
            reclassified=self.reclassified + later.reclassified,
        )

    def document(self) -> dict[str, object]:
        """This result as its shared JSON document (#2874)."""
        document: dict[str, object] = {
            "message_id": self.message_id,
            "delivered": list(self.delivered),
            "quarantined": list(self.quarantined),
            "pending": list(self.pending),
            "superseded": list(self.superseded),
            "blocked": self.blocked,
            "outcome": self.outcome,
        }
        if self.cancelled:
            document["cancelled"] = list(self.cancelled)
        if self.unknown:
            document["unknown"] = list(self.unknown)
        return document


class _PossiblySubmitted(AgentDeliveryError):
    """The atomic pane injection happened, but its working transition was not observed."""

    def __init__(
        self, message: str, *, misroute: bool = False, recipient_changed: bool = False,
    ) -> None:
        super().__init__(message)
        #: The pane failed its recipient check right after input was written.
        self.misroute = misroute
        #: The pane stopped holding the verified recipient around the
        #: confirmation, so pane-level screen evidence cannot attribute the
        #: prompt to the intended program (#2874/#2875).
        self.recipient_changed = recipient_changed


class _Misrouted(AgentDeliveryError):
    """The prompt reached the wrong program, which was told to ignore it; retry is safe."""


#: Misroutes tolerated for one message before it is quarantined instead of retried.
MAX_MISROUTES = 2


class _NotStaged(AgentDeliveryError):
    """Nothing was typed into the pane, so the prompt remains safe to retry."""


class _ArtifactTooLarge(AgentDeliveryError):
    """A configured serialized-artifact limit would be exceeded."""


class _CopyIdMismatch(AgentDeliveryError):
    """A queue copy names a different message id than its file name.

    Kept apart from a torn copy, because a lone torn archive stays
    forensic while a copy that isn't the prompt its name claims
    refuses by name wherever copies are read.
    """


_MESSAGE_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,254}\Z")

#: What kind of prompt a producer queued, stamped at enqueue as
#: `send_kind` so work and notices aren't told apart by guessing at
#: message IDs. The set is the shared queue schema's, in its order;
#: cloud is a transport, never a kind. Only a producer inside this
#: package names one: the public wrappers are ordinary, so nothing
#: a caller passes can claim to be a brief, a goal, or a notice.
SEND_KINDS = (
    "ordinary", "watcher-notice", "restore", "charter", "orientation",
    "raw", "status-request", "recovery-continue", "restart-notice",
    "handoff", "brief", "goal", "bridge-notice", "owner-prompt",
    "system-request",
)


def _validated_send_kind(send_kind: str) -> str:
    if send_kind not in SEND_KINDS:
        raise AgentDeliveryError(
            f"unknown send_kind {send_kind!r}: a producer names one of "
            f"{', '.join(SEND_KINDS)}")
    return send_kind

_U64_MAX = (1 << 64) - 1

#: Item field: how a drain must order this item against the rest of
#: its queue. Writers put it on an ordinary ``inbox/`` item, never
#: ``inbox.v2/``, so every current drainer of either edition can see
#: and honour it; a drainer older than the field ignores it, which is
#: the named cost of a rollback.
DELIVERY_ORDER = "delivery_order"
#: Fields an operator's cancel of a failed barrier records on the filing.
DELIVERY_ORDER_RELEASED_AT = "delivery_order_released_at"
DELIVERY_ORDER_RELEASE_REASON = "delivery_order_release_reason"
#: When a drainer first recorded a barrier holding this ordinary item.
#: The stamp is the item's durable exemption from the pending bound,
#: so releasing the barrier can't expire work whose receipt had
#: promised no deadline.
DELIVERY_ORDER_HELD_AT = "delivery_order_held_at"


@dataclass(frozen=True)
class DeliveryBarrier:
    """An in-flight barrier holds everything; the rest rank together.

    A revive's orientation is sequence 0 and its auto-fresh notice is
    1. Pending and failed barriers rank by sequence, so only a pending
    head may type and nothing types behind a failed one. Everything
    else is held, owner work included, because the work carried beside
    the teaching names nothing that could hold it and its older
    ``queued_at`` would otherwise type it first. A barrier filed failed
    still stands: it keeps holding until transcript proof reclassifies
    it delivered, a same-id resend proves it never arrived, or an
    operator cancels it.
    """

    sequence: int


@dataclass(frozen=True)
class DeliveryAfter:
    """Held only while ``id`` is pending or inflight.

    A processed, failed, cancelled, expired, superseded or missing
    dependency all release it, because teaching a fresh lane beats
    wedging it on a crash mid-pair or a processed item a carry didn't
    bring. A barrier holds it like anything else.
    """

    id: str


#: The one typed form an enqueue accepts; there's no free-form fields
#: dict, because the queue document stays closed.
DeliveryOrder = DeliveryBarrier | DeliveryAfter


def _parsed_delivery_order(
    document: dict[str, object], identifier: str | None = None,
) -> tuple[DeliveryOrder | None, str | None]:
    """``(order, problem)`` for a document, mirroring the queue crate exactly.

    Both are ``None`` when the field is absent. Anything present that
    isn't exactly one of the two shapes is malformed in the same
    words, extra keys, a fractional or oversized sequence, an ``id``
    that isn't a valid message identifier, and an item waiting on
    itself included, because a drain has to file such an item invalid
    at its own turn instead of guessing what its writer meant.
    ``null`` is present, so it's malformed rather than absent.
    ``identifier`` is the file name a drain knows the item by, which is
    what a dependency names; without it the document's own id stands.
    """
    if DELIVERY_ORDER not in document:
        return None, None
    value = document[DELIVERY_ORDER]
    if not isinstance(value, dict):
        return None, "delivery_order must be an object"
    kind = value.get("kind")
    if kind == "barrier":
        if set(value) != {"kind", "sequence"}:
            return None, "delivery_order barrier must carry exactly kind and sequence"
        sequence = value["sequence"]
        if type(sequence) is not int or not 0 <= sequence < (1 << 32):
            return None, "delivery_order barrier sequence must be a whole number that fits u32"
        return DeliveryBarrier(sequence), None
    if kind == "after":
        if set(value) != {"kind", "id"}:
            return None, "delivery_order after must carry exactly kind and id"
        dependency = value["id"]
        if not isinstance(dependency, str):
            return None, "delivery_order after id must be a string"
        if _MESSAGE_ID.fullmatch(dependency) is None:
            return None, (
                "delivery_order after id: message id must be 1-255 ASCII letters, "
                "digits, dots, underscores, or hyphens and must start with a letter "
                "or digit")
        if (identifier if identifier is not None else document.get("id")) == dependency:
            return None, "delivery_order after names the item itself, so it could never settle"
        return DeliveryAfter(dependency), None
    if isinstance(kind, str):
        return None, f"delivery_order kind {json.dumps(kind, ensure_ascii=False)} is not barrier or after"
    return None, "delivery_order kind must be barrier or after"


def _delivery_order_document(order: DeliveryOrder, identifier: str) -> dict[str, object]:
    """The exact JSON of ``order``, refused here when it couldn't be read back."""
    if isinstance(order, DeliveryBarrier):
        document: dict[str, object] = {"kind": "barrier", "sequence": order.sequence}
    elif isinstance(order, DeliveryAfter):
        document = {"kind": "after", "id": order.id}
    else:
        raise AgentDeliveryError("delivery_order must be a DeliveryBarrier or DeliveryAfter")
    _parsed, problem = _parsed_delivery_order({"id": identifier, DELIVERY_ORDER: document})
    if problem is not None:
        raise AgentDeliveryError(f"queued message {identifier}: {problem}")
    return document


@dataclass(frozen=True)
class _OrderGate:
    """What a drain may do with one pending prompt: type it, hold it
    with the reason named, or file it because its own order is
    malformed and its turn has come.

    A held gate keeps the reason's core and the escape beside it
    apart, since which escape a receipt may promise depends on the
    queue it reads. A pane queue has the cancel and the same-id
    recheck; beside a rename or revive journal the cancel still
    works while a resend loads first and refuses; and nothing
    settles an archived queue, so it gets no live escape. The Rust
    edition's wrapper queue is the fourth context, which this
    edition refuses by name instead. A malformed head needs no
    suffix, but the work behind it still needs an operator, since
    the head files invalid and keeps holding.
    """

    kind: str  # "eligible", "held" or "malformed"
    detail: str = ""
    escape: str = ""  # "", "failed" or "malformed_head"

    @property
    def needs(self) -> str:
        """What the prompt needs: "waits", "operator" or "malformed"."""
        if self.kind == "malformed":
            return "malformed"
        return "operator" if self.escape else "waits"

    def render(self, context: str = "pane") -> str:
        """The held reason in ``context``'s words."""
        if self.escape != "failed":
            return self.detail
        return self.detail + {
            "pane": (", which is filed failed and keeps holding the queue until an "
                     "operator answers it; the Rust cancel verb always releases it, "
                     "and a same-id resend rechecks arrival"),
            "journal": (", which is filed failed and keeps holding the queue until "
                        "an operator answers it; the Rust cancel verb always "
                        "releases it and works beside the journal, though an "
                        "operation that's actually running may defer it, and a "
                        "same-id resend rechecks arrival only once the journal "
                        "completes"),
            "archived": (", which is filed failed and held the queue when the "
                         "recipient was archived"),
        }[context]


@dataclass
class _StandingItem:
    id: str
    path: str
    document: dict[str, object]
    phase: str  # "pending", "inflight", "delivered", "failed" or "cancelled"


def _queue_order_key(path: str, document: dict[str, object] | None) -> tuple[bool, float, str, int]:
    """The queue-order key of one item, as the queue crate sorts a lane.

    Items without a finite numeric ``queued_at`` first, then the time,
    the file name, and ``inbox/`` before ``inbox.v2/``. Barriers tie
    in queue order rather than in whatever order a selection pass
    left them.
    """
    queued_at = document.get("queued_at") if document is not None else None
    seconds: float | None = None
    if isinstance(queued_at, (int, float)) and not isinstance(queued_at, bool):
        try:
            value = float(queued_at)
        except OverflowError:
            value = math.inf
        if math.isfinite(value):
            seconds = 0.0 if value == 0.0 else value
    return (seconds is not None, seconds or 0.0, os.path.basename(path),
            int(os.path.basename(os.path.dirname(path)) == "inbox.v2"))


def _barrier_rank(
    document: dict[str, object], identifier: str,
) -> tuple[int, int] | None:
    """How a barrier ranks among barriers, or ``None`` when it isn't one.

    A malformed order ranks ahead of every valid barrier, because it
    counts as a barrier head for the others and no ordering beside it
    can be trusted until an operator has seen it. That includes one
    already filed failed, since the teaching is still the teaching.
    """
    order, problem = _parsed_delivery_order(document, identifier)
    if problem is not None:
        return (0, 0)
    return (1, order.sequence) if isinstance(order, DeliveryBarrier) else None


def _standing_items(root: str, max_artifact_bytes: int | None = None) -> list[_StandingItem]:
    """Every readable item pending or inflight, pending ones in queue order.

    The file name is the identifier, because that's what a dependency
    names and what a claim moves. An unreadable item is left out,
    since the drain quarantines it at its own turn and no order can be
    read from it meanwhile. ``inbox.v2/`` counts here even though
    this edition won't drain it, because a receipt has to answer for
    the queue as the other edition left it.
    """
    standing: list[_StandingItem] = []
    for lane, phase in (("inbox", "pending"), ("inbox.v2", "pending"), ("inflight", "inflight")):
        directory = os.path.join(root, lane)
        try:
            names = os.listdir(directory)
        except OSError:
            continue
        for name in names:
            if not name.endswith(".json") or _MESSAGE_ID.fullmatch(name[:-5]) is None:
                continue
            path = os.path.join(directory, name)
            try:
                document = _load(path, max_artifact_bytes=max_artifact_bytes)
            except (AgentDeliveryError, OSError):
                continue
            standing.append(_StandingItem(name[:-5], path, document, phase))
    standing.sort(key=lambda item: (item.phase == "inflight",
                                    _queue_order_key(item.path, item.document)))
    return standing


def _failed_directories(root: str) -> list[str]:
    """``failed/`` and the dated archives an acknowledged failure moves to."""
    try:
        archives = sorted(name for name in os.listdir(root)
                          if name.startswith("failed-archive-"))
    except OSError:
        archives = []
    return [os.path.join(root, "failed")] + [os.path.join(root, name) for name in archives]


def _failed_barrier_released(root: str, identifier: str, document: dict[str, object]) -> bool:
    """Whether an operator already released this failed barrier."""
    released = document.get(DELIVERY_ORDER_RELEASED_AT)
    return (isinstance(released, (int, float)) and not isinstance(released, bool)
            or os.path.lexists(os.path.join(root, "cancel", f"{identifier}.json"))
            or os.path.lexists(os.path.join(root, "cancelled", f"{identifier}.json")))


def _holding_failed_barriers(
    root: str, max_artifact_bytes: int | None = None,
) -> list[_StandingItem]:
    """The failed barriers still holding this queue, as the Rust edition reads them.

    Acknowledging a digest is tidying, not an operator's word about the
    teaching, so an archived barrier counts too. A failed item that
    isn't a barrier never appears, which is why a failed slash dependency
    still releases its teaching. An unreadable filing can't appear, since
    no order can be read from it.
    """
    holding: list[_StandingItem] = []
    for directory in _failed_directories(root):
        try:
            names = sorted(os.listdir(directory))
        except OSError:
            continue
        for name in names:
            if not name.endswith(".json") or _MESSAGE_ID.fullmatch(name[:-5]) is None:
                continue
            path = os.path.join(directory, name)
            try:
                document = _load(path, max_artifact_bytes=max_artifact_bytes)
            except (AgentDeliveryError, OSError):
                continue
            if (_barrier_rank(document, name[:-5]) is not None
                    and not _failed_barrier_released(root, name[:-5], document)):
                holding.append(_StandingItem(name[:-5], path, document, "failed"))
    return holding


def _delivery_order_held(document: dict[str, object]) -> bool:
    """Whether a barrier has been recorded holding this item.

    Only a number is a stamp, as in Rust: a hand-written string
    mustn't become an exemption only one edition keeps.
    """
    held = document.get(DELIVERY_ORDER_HELD_AT)
    return isinstance(held, (int, float)) and not isinstance(held, bool)


def _record_delivery_order_holds(
    root: str, max_artifact_bytes: int | None = None,
) -> list[str]:
    """Stamp the pending work a standing barrier holds, under the lock.

    An ordinary item is held exactly when some barrier stands, because
    the gate ranks every barrier ahead of it, so this needs no per-item
    gate. Drainers call it before recovery, expiry or typing can settle
    the barrier, since the exemption has to be durable before the hold
    it answers can end.
    """
    standing = _standing_items(root, max_artifact_bytes=max_artifact_bytes)
    if not any(_barrier_rank(item.document, item.id) is not None for item in standing) \
            and not _holding_failed_barriers(root, max_artifact_bytes=max_artifact_bytes):
        return []
    stamped = []
    for item in standing:
        if item.phase != "pending" or DELIVERY_ORDER in item.document \
                or _delivery_order_held(item.document):
            continue
        item.document[DELIVERY_ORDER_HELD_AT] = time.time()
        _atomic_json(item.path, item.document, max_artifact_bytes=max_artifact_bytes)
        stamped.append(item.id)
    return stamped


def _finite_seconds(value: object) -> float | None:
    """A numeric stamp as finite seconds, however large the JSON int."""
    if not isinstance(value, (int, float)) or isinstance(value, bool):
        return None
    try:
        seconds = float(value)
    except OverflowError:
        return None
    return seconds if math.isfinite(seconds) else None


def _latest_settled_barrier(
    root: str, max_artifact_bytes: int | None = None,
) -> float | None:
    """When the latest barrier in this queue settled, if one records it.

    Expiry asks this only for work it would otherwise set aside, so a
    queue whose barrier settled under a build that wrote no held stamp
    still keeps the work that barrier held.
    """
    latest: float | None = None

    def note(value: object) -> None:
        nonlocal latest
        seconds = _finite_seconds(value)
        if seconds is not None:
            latest = seconds if latest is None else max(latest, seconds)

    def readable(directory: str) -> list[tuple[str, dict[str, object]]]:
        found: list[tuple[str, dict[str, object]]] = []
        try:
            names = sorted(os.listdir(directory))
        except OSError:
            return found
        for name in names:
            if not name.endswith(".json") or _MESSAGE_ID.fullmatch(name[:-5]) is None:
                continue
            try:
                found.append((name[:-5], _load(
                    os.path.join(directory, name), max_artifact_bytes=max_artifact_bytes)))
            except (AgentDeliveryError, OSError):
                continue
        return found

    for phase, field in (("processed", "confirmed_at"), ("cancelled", "cancelled_at")):
        for identifier, document in readable(os.path.join(root, phase)):
            if _barrier_rank(document, identifier) is not None:
                note(document.get(field))
    for directory in _failed_directories(root):
        for identifier, document in readable(directory):
            if _barrier_rank(document, identifier) is None:
                continue
            note(document.get(DELIVERY_ORDER_RELEASED_AT))
            try:
                # A tombstone isn't a queue item and carries no text,
                # so the item loader would refuse every one of them.
                tombstone = _read_queue_json(
                    os.path.join(root, "cancel", f"{identifier}.json"),
                    "queue tombstone", require_private=False,
                    max_artifact_bytes=max_artifact_bytes)
            except (AgentDeliveryError, OSError):
                continue
            if isinstance(tombstone, dict):
                note(tombstone.get("cancelled_at"))
    return latest


def _settled_barrier_held(document: dict[str, object], settled: float | None) -> bool:
    """Whether a barrier that settled at ``settled`` held this item.

    The one question expiry and receipts share for a queue an older
    build left without a held stamp, so a receipt can't promise a
    bound expiry then refuses to enforce.
    """
    queued_at = _finite_seconds(document.get("queued_at"))
    return (DELIVERY_ORDER not in document and settled is not None
            and queued_at is not None and queued_at <= settled)


def _barrier_has_held(
    root: str, document: dict[str, object], max_artifact_bytes: int | None = None,
) -> bool:
    """Whether a barrier has held this ordinary item at some point.

    Its durable stamp, or a settled barrier's artifact for work
    queued before the stamp existed. A barrier standing now isn't
    asked here, because the gate answers that with its reason.
    """
    return (_delivery_order_held(document)
            or _settled_barrier_held(
                document, _latest_settled_barrier(root, max_artifact_bytes)))


def _record_holds_until(
    root: str, settled_at: float, max_artifact_bytes: int | None = None,
) -> None:
    """Stamp pending ordinary work queued by ``settled_at``, as Rust does."""
    for item in _standing_items(root, max_artifact_bytes=max_artifact_bytes):
        queued_at = _finite_seconds(item.document.get("queued_at"))
        if (item.phase != "pending" or DELIVERY_ORDER in item.document
                or _delivery_order_held(item.document)
                or (queued_at is not None and queued_at > settled_at)):
            continue
        item.document[DELIVERY_ORDER_HELD_AT] = time.time()
        _atomic_json(item.path, item.document, max_artifact_bytes=max_artifact_bytes)


def _record_holds_before_consolidation(
    root: str, identifier: str, copies: list[_StandingItem],
    max_artifact_bytes: int | None = None,
) -> None:
    """Stamp held work before a consolidation removes its proof.

    A tombstone or a cancelled copy already ended the gate hold, so
    recording standing holds sees nothing to stamp, and the settled
    artifact that rescues the work at expiry is exactly what the
    move deletes. The work queued by the latest settled barrier
    takes its stamp first; a tombstone with no usable time counts
    as now, as the Rust settle has it. This edition still doesn't
    settle a failed barrier's tombstone in general, since a Rust
    drain clears that shape; it only keeps the exemption when its
    own consolidation is about to take the artifact away.
    """
    _record_delivery_order_holds(root, max_artifact_bytes)
    settled = _latest_settled_barrier(root, max_artifact_bytes)
    tombstone = os.path.join(root, "cancel", f"{identifier}.json")
    if os.path.lexists(tombstone) and any(
            copy.phase == "failed"
            and _barrier_rank(copy.document, identifier) is not None
            for copy in copies):
        try:
            document = _read_queue_json(
                tombstone, "queue tombstone", require_private=False,
                max_artifact_bytes=max_artifact_bytes)
        except (AgentDeliveryError, OSError):
            document = None
        at = (_finite_seconds(document.get("cancelled_at"))
              if isinstance(document, dict) else None)
        at = time.time() if at is None else at
        settled = at if settled is None else max(settled, at)
    if settled is not None:
        _record_holds_until(root, settled, max_artifact_bytes)


def _barriers_in_order(
    standing: list[_StandingItem], phases: tuple[str, ...],
) -> list[_StandingItem]:
    # Pending and failed barriers rank together, so a pending sequence 0
    # still types in front of a failed sequence 1.
    barriers = [item for item in standing
                if item.phase in phases and _barrier_rank(item.document, item.id) is not None]
    barriers.sort(key=lambda item: (_barrier_rank(item.document, item.id),
                                    _queue_order_key(item.path, item.document)))
    return barriers


def _order_hold(identifier: str, what: str) -> str:
    """What holds a prompt, in words ``classify_blocked`` calls other.

    That wording is deliberate: a gate isn't a busy pane or a held
    lock, and saying so in those words would make an urgent send in
    the other edition press Escape on a pane that isn't busy.
    """
    return f"held by delivery order: {identifier} waits for {what}"


def _delivery_order_gate(
    root: str, identifier: str, document: dict[str, object],
    max_artifact_bytes: int | None = None,
) -> _OrderGate:
    """Whether ``identifier`` may type now, judged against the standing queue.

    This is the decisive check, and the drain runs it at claim time as
    well as at selection, because the delivery lock drops during
    readiness waits and a barrier can arrive, or settle, while a
    prompt waits. Inflight counts throughout: recovery settles dead
    claims only at the start of a drain, so a barrier or dependency
    in flight is a concurrent drain typing it right now, and nothing
    pending may pass it. A barrier filed failed counts too, however it
    got there — the attempt bound, a proven non-arrival, crash recovery,
    a malformed order — because the filing says the teaching didn't
    land. It keeps holding until an operator requeues or cancels it, or
    transcript proof reclassifies it delivered. Only barriers join from
    ``failed/``, so a failed slash dependency still releases its teaching.
    """
    standing = _standing_items(root, max_artifact_bytes)
    # The caller's copy is the one it would claim, so it stands in for
    # the file even when an edit landed between the two reads.
    for item in standing:
        if item.id == identifier and item.phase == "pending":
            item.document = document
            break
    else:
        standing.append(_StandingItem(
            identifier, os.path.join(root, "inbox", f"{identifier}.json"), document, "pending"))
    holding = _holding_failed_barriers(root, max_artifact_bytes)
    # A pending barrier beside its own holding failed barrier ranks as
    # the filing, never as a head that may type: an older requeue or a
    # recovery that returned a claim can leave both copies standing,
    # and only the claim check's hold (or a resend's recheck) may
    # settle that pair.
    held_ids = {item.id for item in holding}
    standing = [item for item in standing
                if not (item.phase == "pending" and item.id in held_ids)]
    standing.extend(holding)

    def hold(item: _StandingItem) -> _OrderGate:
        order, _problem = _parsed_delivery_order(item.document, item.id)
        malformed = not isinstance(order, DeliveryBarrier)
        text = (f"barrier prompt {item.id} (sequence {order.sequence})"
                if isinstance(order, DeliveryBarrier)
                else f"prompt {item.id}, whose delivery_order is malformed")
        escape = ("failed" if item.phase == "failed"
                  else "malformed_head" if malformed else "")
        return _OrderGate("held", _order_hold(identifier, text), escape)

    inflight = _barriers_in_order(standing, ("inflight",))
    if inflight:
        return hold(inflight[0])
    heads = _barriers_in_order(standing, ("pending", "failed"))
    if heads:
        # The phase counts beside the id: a duplicate pending copy of a
        # holding filing was dropped above, so only a pending head may type.
        if heads[0].id != identifier or heads[0].phase != "pending":
            return hold(heads[0])
        _order, problem = _parsed_delivery_order(document, identifier)
        return _OrderGate("malformed", problem) if problem is not None else _OrderGate("eligible")
    order, _problem = _parsed_delivery_order(document, identifier)
    if isinstance(order, DeliveryAfter) and any(
            item.id == order.id and item.phase != "failed" for item in standing):
        return _OrderGate("held", _order_hold(identifier, f"prompt {order.id}"))
    return _OrderGate("eligible")


def _delivery_order_hold(
    root: str, identifier: str, document: dict[str, object],
    max_artifact_bytes: int | None = None, context: str = "pane",
) -> tuple[str, str] | None:
    """The gate detail for a pending prompt, in ``context``'s words,
    with what the prompt needs beside it.

    A malformed head answers with its own invalidity, since the next
    drain files it rather than typing it and a receipt must not
    promise otherwise. No drain is coming for an archived one, so
    that context doesn't promise the filing either.
    """
    gate = _delivery_order_gate(root, identifier, document, max_artifact_bytes)
    if gate.kind == "held":
        return gate.render(context), gate.needs
    if gate.kind == "malformed":
        core = (f"held by delivery order: {identifier} carries a malformed "
                f"delivery_order ({gate.detail})")
        return (core + (", and no live drain will file it invalid or type what "
                        "it holds" if context == "archived" else
                        ", so the next drain files it invalid, and it keeps "
                        "holding the queue until an operator cancels it with "
                        "the Rust edition's cancel verb"), gate.needs)
    return None


def _delivery_ordered(paths: list[str], max_artifact_bytes: int | None = None) -> list[str]:
    """``paths`` in an order a drain may take them in.

    Barriers first by sequence and queue order, then the rest as
    given, except that an ``after`` item never stands ahead of a
    dependency present beside it. Ordering at selection only saves
    waits; it can't be the rule itself, because a barrier should
    release the queue behind it within the same drain and one can
    arrive while an item waits, so the gate decides again at claim
    time. A dependency cycle a hand edit wrote keeps its given order
    here, and the gate then holds every member, which is at least
    visible in each receipt.
    """
    selected: list[tuple[str, str, dict[str, object] | None]] = []
    for path in paths:
        try:
            document: dict[str, object] | None = _load(path, max_artifact_bytes=max_artifact_bytes)
        except (AgentDeliveryError, OSError):
            document = None
        name = os.path.basename(path)
        selected.append((path, name[:-5] if name.endswith(".json") else "", document))
    barriers = [item for item in selected
                if item[2] is not None and _barrier_rank(item[2], item[1]) is not None]
    rest = [item for item in selected if item not in barriers]
    barriers.sort(key=lambda item: (_barrier_rank(item[2] or {}, item[1]),
                                    _queue_order_key(item[0], item[2])))
    ordered = [item[0] for item in barriers]
    done = [False] * len(rest)
    visiting = [False] * len(rest)

    def visit(at: int) -> None:
        if done[at] or visiting[at]:
            return
        visiting[at] = True
        document = rest[at][2]
        if document is not None:
            order, _problem = _parsed_delivery_order(document, rest[at][1])
            if isinstance(order, DeliveryAfter):
                for dependency, item in enumerate(rest):
                    if item[1] == order.id:
                        visit(dependency)
                        break
        visiting[at] = False
        done[at] = True
        ordered.append(rest[at][0])

    for at in range(len(rest)):
        visit(at)
    return ordered
# Bound diagnostic text before JSON escaping. ASCII control characters can require
# six serialized bytes per UTF-8 byte, which the reservation envelopes include.
QUEUE_ERROR_MAX_BYTES = 2000
_LONGEST_JSON_FLOAT = -1.7976931348623157e308


def _json_text(document: dict[str, object], *, allow_nan: bool = True) -> str:
    return json.dumps(document, indent=2, sort_keys=True, allow_nan=allow_nan) + "\n"


_UPDATE_ENVELOPE: dict[str, object] = {
    "delivery_attempts": _U64_MAX + 1,
    "tui_delivery_attempts": _U64_MAX + 1,
    "delivery_state": "processed",
    "delivery_error": "\x00" * QUEUE_ERROR_MAX_BYTES,
    "possibly_submitted": True,
    "probable_misroute": True,
    "recipient_changed": True,
    "misroutes": [
        {"at": _LONGEST_JSON_FLOAT, "error": "\x00" * QUEUE_ERROR_MAX_BYTES}
    ] * MAX_MISROUTES,
    "delivery_blocked_at": _LONGEST_JSON_FLOAT,
    "inflight_at": _LONGEST_JSON_FLOAT,
    "delivery_failed_at": _LONGEST_JSON_FLOAT,
    "confirmed_at": _LONGEST_JSON_FLOAT,
    # The definite-state verdict fields (#2874/#2875): the pre-typing
    # baseline counts (bounded by the screen and scrollback windows), the
    # confirmed input stamps, and the reach record (evidence quotes at
    # most 300 characters of detail beside its fixed wording).
    "transcript_baseline": {"visible": 100000, "scrollback": 100000},
    "paste_started_at": _LONGEST_JSON_FLOAT,
    "paste_written_at": _LONGEST_JSON_FLOAT,
    "key_sent_at": _LONGEST_JSON_FLOAT,
    "prompt_written_at": _LONGEST_JSON_FLOAT,
    "transcript_proof": "x" * 400,
    "verified_submission": True,
    "reached_target": "proven_not",
    "reached_pane": "yes",
    "reached_pane_evidence": "x" * 400,
    "reached_other": "x" * 255,
    "reached_legacy": True,
    "typing_began": True,
    "delivery_pane": "x" * 255,
    DELIVERY_ORDER_HELD_AT: _LONGEST_JSON_FLOAT,
    "blocked_reason": "recipient_refused",
    "blocked_passes": 100000,
    "blocked_screen": "f" * 64,
}
# Adding these fields to a nonempty, identically formatted object grows it by
# at most this many bytes (exclude the envelope's braces and final newline).
QUEUE_UPDATE_MAX_BYTES = len(_json_text(_UPDATE_ENVELOPE).encode("utf-8")) - 3
QUEUE_ERROR_SIDECAR_MAX_BYTES = len(_json_text({
    "artifact": "x" * 255 + ".json",
    "outcome": "possibly_submitted",
    "error": "\x00" * QUEUE_ERROR_MAX_BYTES,
    "failed_at": _LONGEST_JSON_FLOAT,
}).encode("utf-8"))


def _validate_artifact_limit(max_artifact_bytes: int | None) -> None:
    if max_artifact_bytes is not None and (
        type(max_artifact_bytes) is not int or max_artifact_bytes <= 0
    ):
        raise AgentDeliveryError("max_artifact_bytes must be a positive integer or None")


def _serialized_json(
    document: dict[str, object], max_artifact_bytes: int | None, *, allow_nan: bool = True,
) -> str:
    _validate_artifact_limit(max_artifact_bytes)
    serialized = _json_text(document, allow_nan=allow_nan)
    if max_artifact_bytes is not None:
        size = len(serialized.encode("utf-8"))
        if size > max_artifact_bytes:
            raise _ArtifactTooLarge(
                f"queue artifact needs {size} bytes, exceeding max_artifact_bytes={max_artifact_bytes}"
            )
    return serialized


def _effective_artifact_limit(max_artifact_bytes: int | None) -> int | None:
    """An opted-in staging bound also bounds queue reads and diagnostics."""
    _validate_artifact_limit(max_artifact_bytes)
    policy = _ACTIVE_ATOMIC_POLICY.get()
    if policy is None:
        return max_artifact_bytes
    _validate_artifact_limit(policy.max_bytes)
    return policy.max_bytes if max_artifact_bytes is None else min(max_artifact_bytes, policy.max_bytes)


def _bounded_error(error: str, max_artifact_bytes: int | None) -> str:
    if max_artifact_bytes is None:
        return error
    return error[:QUEUE_ERROR_MAX_BYTES].encode("utf-8", errors="replace")[:QUEUE_ERROR_MAX_BYTES].decode("utf-8", errors="ignore")


def queue_artifact_reservation_bytes(text: str, *, message_id: str) -> int:
    """Upper bound on a bounded enqueue artifact after every delivery update.

    This includes JSON escaping, the longest float timestamp, and capped errors.
    Reserve twice this size for an atomic replacement's temporary copy, plus
    ``QUEUE_ERROR_SIDECAR_MAX_BYTES`` for the failure sidecar. Queue control files
    (including target.json) need a separate reservation. For existing artifacts
    with additional fields, reserve their serialized size plus
    ``QUEUE_UPDATE_MAX_BYTES`` instead; this helper covers enqueue's schema only.
    """
    if not text or _MESSAGE_ID.fullmatch(message_id) is None:
        raise AgentDeliveryError("reservation needs nonempty text and a valid message id")
    initial: dict[str, object] = {
        "id": message_id, "text": text,
        "queued_at": _LONGEST_JSON_FLOAT, "delivery_attempts": 0,
        # The longest kind the schema names, so the bound covers the
        # stamp whatever producer queues the prompt.
        "send_kind": max(SEND_KINDS, key=len),
    }
    return len(_json_text(initial).encode("utf-8")) + QUEUE_UPDATE_MAX_BYTES


def _reject_json_constant(value: str) -> None:
    raise ValueError(f"non-standard JSON constant {value!r}")


def _reject_duplicate_json_keys(pairs: list[tuple[str, object]]) -> dict[str, object]:
    document: dict[str, object] = {}
    for key, value in pairs:
        if key in document:
            raise ValueError(f"duplicate JSON object key {key[:80]!r}")
        document[key] = value
    return document


def _validate_json_depth(value: object, *, maximum: int = 64, finite: bool = True) -> None:
    """Refuse JSON past this reader's shape bound.

    Python's reader accepts a lone surrogate and nesting far past
    any recursion limit, where serde refuses a surrogate and stops
    at its own, deeper nesting limit. Letting either through only
    moved the refusal: a surrogate deadline or tombstone reason
    raised ``UnicodeEncodeError`` out of the drain, and a deeply
    nested one raised ``RecursionError`` in the atomic write, each
    leaving the item where it stood. Refusing both here gives the
    document the answer each site already gives a torn one, which
    isn't one answer everywhere: a lone standing prompt quarantines
    its raw bytes at its turn, in this edition a damaged duplicate
    errors with nothing moved (Rust's pane turn loads the pending
    copy first, so a damaged one beside a processed record alone
    quarantines raw there), an unreadable tombstone says nothing,
    and a scan
    that skips what it can't read skips this too. Only the bounded
    readers also refuse a non-finite number: the generic queue has
    always typed a prompt whose ``queued_at`` overflows a float,
    taking it as untimed.
    """
    pending: list[tuple[object, int]] = [(value, 0)]
    while pending:
        current, depth = pending.pop()
        if depth > maximum:
            raise ValueError(f"JSON nesting exceeds {maximum} levels")
        if finite and isinstance(current, float) and not math.isfinite(current):
            raise ValueError("JSON numbers must be finite")
        if isinstance(current, str) and re.search(r"[\ud800-\udfff]", current):
            raise ValueError("JSON strings must not carry a lone surrogate")
        if isinstance(current, dict):
            pending.extend((item, depth + 1) for item in current.values())
            pending.extend((key, depth + 1) for key in current)
        elif isinstance(current, (list, tuple)):
            pending.extend((item, depth + 1) for item in current)


def _real(path: str) -> str:
    return os.path.realpath(os.path.abspath(path))


def _pane_cwd_matches(reported: str, recorded: str) -> bool:
    """Whether a live pane cwd is the recorded directory (#2342).

    The ordinary match comes first, so a real directory literally named
    ``x (deleted)`` is still itself. Otherwise only the kernel's one exact
    `` (deleted)`` suffix is accepted, and only when ``lstat`` proves the
    suffixed path not found: an existing literal directory or dangling
    link, and every other error, fail closed. The stripped path is then
    compared as an ordinary cwd is, so a removed directory and one
    recreated at the same path both match, while another path never does.
    This resolver-only rule does not widen the recipient check before
    typing or any ownership proof elsewhere.
    """
    if _real(reported) == _real(recorded):
        return True
    suffix = " (deleted)"
    if not reported.endswith(suffix):
        return False
    stripped = reported[:-len(suffix)]
    if not stripped:
        return False
    try:
        os.lstat(reported)
    except FileNotFoundError:
        return _real(stripped) == _real(recorded)
    except OSError:
        return False
    return False


def _validate(client: HerdrClient, info: AgentPaneInfo, target: Target) -> None:
    failures: list[str] = []
    if target.expected_agent is not None and info.agent != target.expected_agent:
        failures.append(f"agent is {info.agent!r}, expected {target.expected_agent!r}")
    if target.session_agent is not None and info.session_agent != target.session_agent:
        failures.append(f"session agent is {info.session_agent!r}, expected {target.session_agent!r}")
    if target.session_value is not None and info.session_value != target.session_value:
        failures.append(f"session is {info.session_value!r}, expected {target.session_value!r}")
    if target.expected_workspace is not None:
        label = client.workspace_label(info.workspace_id)
        if label != target.expected_workspace:
            failures.append(f"workspace is {label!r}, expected {target.expected_workspace!r}")
    if target.expected_cwd is not None and not _pane_cwd_matches(info.cwd, target.expected_cwd):
        failures.append(f"cwd is {info.cwd!r}, expected {_real(target.expected_cwd)!r}")
    if failures:
        raise AgentDeliveryError(f"refusing pane {info.pane_id}: " + "; ".join(failures))


def probe_timeout_message(timeout: float) -> str:
    """The `probe_error` text of a fleet-listing row whose probe passed
    its deadline."""
    if timeout >= 1:
        return f"probe timed out after {int(timeout)}s"
    return f"probe timed out after {round(timeout * 1000)}ms"


#: Herdr codes for a target that no longer exists, as the Rust
#: client's one spelling judges them.
_MISSING_TARGET_CODES = frozenset({
    "workspace_not_found", "tab_not_found", "pane_not_found",
})


def resolve_target(client: HerdrClient, target: Target, *, deadline: float | None = None, timeout: float | None = None) -> AgentPaneInfo:
    """Resolve by stable session when supplied, then revalidate every asserted field."""
    if not (target.pane_id or target.session_value):
        raise AgentDeliveryError("target needs --pane or a stable session value")
    asserted_pane_id = target.pane_id
    pane_id = asserted_pane_id
    bound: tuple[float, float] | None = None
    if deadline is not None:
        if timeout is None:
            raise ValueError("a resolve deadline requires its timeout")
        bound = (deadline, timeout)
    if target.session_value is not None:
        matches: list[str] = []
        for pane in client.panes():
            if bound is not None and time.monotonic() >= bound[0]:
                raise AgentDeliveryError(probe_timeout_message(bound[1]))
            try:
                info = client.pane_info(pane.pane_id)
            except HerdrUnavailable as exc:
                # A pane that closed between the listing and its read
                # isn't a live match and can't be a duplicate either,
                # so the scan passes it by, as the session-bind scan
                # does. The asserted pane keeps its refusal, since
                # that one is the target's own absence rather than a
                # neighbour's; a session-only target asserts none, so
                # every missing pane is skipped and finding nothing
                # stays the conservative answer below. Any other
                # failure still ends the scan, because a pane nobody
                # could read might be reporting this session.
                if (pane.pane_id != asserted_pane_id
                        and herdr_error_code(str(exc)) in _MISSING_TARGET_CODES):
                    continue
                raise
            # A pane that reports no session can still be the target when its
            # foreground harness argv resumes the session (#947); a reported
            # session stays authoritative and is never overridden by argv.
            derived: str | None = None
            if info.session_value is None and target.session_agent is not None:
                foreground = getattr(client, "foreground_session", None)
                if foreground is not None:
                    try:
                        derived = foreground(pane.pane_id, target.session_agent)
                    except Exception:
                        derived = None
            effective = info.session_value if info.session_value is not None else derived
            agent_matches = target.session_agent is None or (
                info.session_agent == target.session_agent
                or (info.session_value is None and effective == target.session_value)
            )
            if effective == target.session_value and agent_matches:
                matches.append(pane.pane_id)
        if len(matches) != 1:
            raise AgentDeliveryError(
                f"expected exactly one live pane for session {target.session_value!r}, found {len(matches)}"
            )
        pane_id = matches[0]
        if asserted_pane_id is not None and asserted_pane_id != pane_id:
            raise AgentDeliveryError(
                f"refusing session target pane {pane_id!r}: expected exact pane {asserted_pane_id!r}"
            )
    if pane_id is None:
        raise AgentDeliveryError("target needs --pane or a stable session value")
    if bound is not None and time.monotonic() >= bound[0]:
        raise AgentDeliveryError(probe_timeout_message(bound[1]))
    info = client.pane_info(pane_id)
    # Validate against the argv-derived session when the pane reports none
    # (#947); the returned info keeps Herdr's reported fields untouched.
    if info.session_value is None and target.session_agent is not None:
        foreground = getattr(client, "foreground_session", None)
        derived_value: str | None = None
        if foreground is not None:
            try:
                derived_value = foreground(pane_id, target.session_agent)
            except Exception:
                derived_value = None
        if derived_value is not None:
            _validate(client, _dataclass_replace(
                info, session_agent=target.session_agent, session_value=derived_value), target)
            return info
    _validate(client, info, target)
    return info


def _fsync_dir(path: str) -> None:
    descriptor = os.open(path, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0))
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def _dirs(root: str) -> tuple[str, str, str, str]:
    return tuple(os.path.join(root, name) for name in ("inbox", "inflight", "processed", "failed"))  # type: ignore[return-value]


_HEX_RUN = re.compile(r"[0-9a-f]+")


def _marker_of(token: str) -> str:
    return "sha256:" + hashlib.sha256(token.encode("utf-8")).hexdigest()[:12]


def _mask_archive_segment(segment: str) -> str:
    """An archive directory segment (``NAME-<token>``) as it may be shown.

    The token part masks fail-closed, and the mask is idempotent: an
    already-masked segment (``NAME-sha256:<12 hex>``) is left alone, so
    a name-aware pass and this scan produce the token's one marker.
    The token part is located from the right when it has a
    recognisable shape (32 hex, a digits-digits generation, or a
    digit-bearing tail), so dashed agent names keep their marker;
    otherwise it falls back to masking after the first ``-``. A
    ``-stale-<record sha256>`` segment holds a digest and stays
    readable.
    """
    at = segment.rfind("-sha256:")
    if at >= 0:
        tail = segment[at + len("-sha256:"):]
        digits = tail[:-len("-adopt-failed")] if tail.endswith("-adopt-failed") else tail
        if len(digits) == 12 and all(c in "0123456789abcdef" for c in digits):
            return segment
    if "-" not in segment:
        return segment
    body, suffix = (segment[:-len("-adopt-failed")], "-adopt-failed") if segment.endswith("-adopt-failed") else (segment, "")
    at = body.rfind("-stale-")
    if at >= 0:
        digest = body[at + len("-stale-"):]
        if len(digest) == 64 and all(c in "0123456789abcdef" for c in digest):
            return segment
    # Standalone scan fails closed on the first `-` (#2743 r8): a
    # right-located split partially leaks dashed tokens. Name-aware
    # passes produce the token's own marker first, and the
    # idempotence guard above preserves it.
    split = body.find("-")
    token = body[split + 1:]
    if not token or token.startswith("sha256:"):
        return segment
    return f"{body[:split]}-{_marker_of(token)}{suffix}"


def _mask_bearing_component(component: str, bearing: str) -> str:
    """One token-bearing path component as it may be shown, failing closed."""
    if bearing in (".revives", ".renames"):
        stem, suffix = (component[:-len(".json")], ".json") if component.endswith(".json") else (component, "")
        if not stem or stem.startswith("sha256:"):
            return component
        return _marker_of(stem) + suffix
    if bearing == "archive":
        return _mask_archive_segment(component)
    if not component or component.startswith("sha256:"):
        return component
    return _marker_of(component)


_CONTEXTS = ((".revives/", ".revives"), (".renames/", ".renames"),
             (".abandoned/", ".abandoned"), ("archive/", "archive"),
             ("archived as ", "archive"))
_SEGMENT_END = re.compile(r"[\s/\)\]\"',;]")


def display_token_shapes(name: str) -> str:
    """A path or file name as it may be shown: token-shaped segments become markers.

    Maximal lowercase-hex runs are scanned: a ``<digits>-<digits>`` run is
    tested first, then an exactly-32 hex generation (digit-led included;
    longer runs are commits or digests, not tokens) -- the same scan the
    other edition runs. Inside token-bearing contexts (``archive/``,
    ``.revives/``, ``.renames/``, ``.abandoned/``, ``archived as ``) the
    segment after the marker is a token by construction and masks
    regardless of shape, because loaders accept unshaped tokens.
    """
    masked: list[str] = []
    rest = name
    while True:
        found: tuple[int, int, str] | None = None
        for needle, bearing in _CONTEXTS:
            start = 0
            while True:
                at = rest.find(needle, start)
                if at < 0:
                    break
                if needle == "archived as " or at == 0 or rest[at - 1] not in "abcdefghijklmnopqrstuvwxyz0123456789._-":
                    if found is None or at < found[0]:
                        found = (at, len(needle), bearing)
                    break
                start = at + 1
        if found is None:
            masked.append(rest)
            break
        at, needle_len, bearing = found
        masked.append(rest[:at + needle_len])
        rest = rest[at + needle_len:]
        # A token-bearing directory nested under another
        # (.revives/.abandoned/<token>-<secs>) re-arms the masking:
        # the directory name itself is not the token (#2743 r7).
        while True:
            end_match = _SEGMENT_END.search(rest)
            segment_end = end_match.start() if end_match else len(rest)
            segment = rest[:segment_end]
            if segment in (".revives", ".renames", ".abandoned", "archive") and rest[segment_end:].startswith("/"):
                masked.append(segment)
                masked.append("/")
                bearing = segment
                rest = rest[segment_end + 1:]
                continue
            masked.append(_mask_bearing_component(segment, bearing))
            rest = rest[segment_end:]
            break
    name = "".join(masked)
    out: list[str] = []
    index = 0
    while index < len(name):
        match = _HEX_RUN.match(name, index)
        if match is None:
            out.append(name[index])
            index += 1
            continue
        run = match.group(0)
        end = match.end()
        if (run.isdigit() and len(run) >= 10 and end < len(name)
                and name[end] == "-" and end + 1 < len(name) and name[end + 1] in "0123456789"):
            tail = end + 1
            while tail < len(name) and name[tail] in "0123456789":
                tail += 1
            out.append("sha256:" + hashlib.sha256(name[index:tail].encode("utf-8")).hexdigest()[:12])
            index = tail
        elif len(run) == 32:
            out.append("sha256:" + hashlib.sha256(run.encode("utf-8")).hexdigest()[:12])
            index = end
        else:
            out.append(run)
            index = end
    return "".join(out)


def display_path(path: str) -> str:
    """A path as it may be shown in an error.

    Only components under a token-bearing directory (``archive``,
    ``.revives``, ``.renames``, ``.abandoned``, or an ``.orphan-`` entry)
    are masked, so commits, digests and queue message ids elsewhere in a
    path stay readable.
    """
    out: list[str] = []
    bearing: str | None = None
    for component in path.split("/"):
        if component in ("archive", ".revives", ".renames", ".abandoned"):
            bearing = component
            out.append(component)
        elif bearing is not None:
            # Only the component naming the generation is masked, and
            # it masks fail-closed; a queue message id deeper in the
            # path stays readable.
            out.append(_mask_bearing_component(component, bearing))
            bearing = None
        elif component.startswith(".orphan-"):
            rest = component[len(".orphan-"):]
            at = rest.rfind("-journal")
            token, suffix = (rest[:at], rest[at:]) if at >= 0 and rest[at + len("-journal"):].isdigit() else (rest, "")
            if not token or token.startswith("sha256:"):
                out.append(component)
            else:
                out.append(f".orphan-{_marker_of(token)}{suffix}")
        else:
            out.append(component)
    return "/".join(out)


def _os_error_text(exc: OSError) -> str:
    """An OSError as it may be shown: its reason, never its file name."""
    return exc.strerror or f"errno {exc.errno}"


def _shown_error(exc: BaseException) -> str:
    """An exception as it may be shown: no token value in its text."""
    if isinstance(exc, OSError):
        return _os_error_text(exc)
    return display_token_shapes(str(exc))


def _validate_private_directory(path: str, purpose: str, *, tighten: bool = False) -> None:
    """Require queue-owned directories to be real, private, and owned by this account."""

    try:
        metadata = os.stat(path, follow_symlinks=False)
    except OSError as exc:
        raise AgentDeliveryError(f"cannot inspect {purpose} {display_path(path)}: {_os_error_text(exc)}") from exc
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.getuid():
        raise AgentDeliveryError(f"unsafe {purpose}: {display_path(path)}")
    if stat.S_IMODE(metadata.st_mode) & 0o077:
        if not tighten:
            raise AgentDeliveryError(f"{purpose} is not private: {display_path(path)}")
        try:
            os.chmod(path, 0o700, follow_symlinks=False)
        except OSError as exc:
            raise AgentDeliveryError(f"cannot make {purpose} private {display_path(path)}: {_os_error_text(exc)}") from exc


def _open_private_lock(path: str, purpose: str) -> int:
    """Open a same-user private lock without following a planted symlink."""

    flags = (os.O_CREAT | os.O_RDWR | getattr(os, "O_CLOEXEC", 0)
             | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
    descriptor = -1
    keep_open = False
    try:
        descriptor = os.open(path, flags, 0o600)
        metadata = os.fstat(descriptor)
        if (
            not stat.S_ISREG(metadata.st_mode)
            or metadata.st_uid != os.getuid()
            or stat.S_IMODE(metadata.st_mode) & 0o077
        ):
            raise AgentDeliveryError(f"unsafe {purpose}: {display_path(path)}")
        keep_open = True
        return descriptor
    except OSError as exc:
        raise AgentDeliveryError(f"cannot open {purpose} {display_path(path)}: {_os_error_text(exc)}") from exc
    finally:
        if descriptor >= 0 and not keep_open:
            os.close(descriptor)


def _open_existing_private_lock(path: str, purpose: str) -> int | None:
    """One standing private lock, or None where none stands (#3085).

    A read creates no lock file, so an absent lock is read
    unlocked: no writer can hold a file that does not stand, and
    a writer that creates one meanwhile is the same torn-read
    window every unlocked read names. A standing lock gets the
    creating helper's whole judgment, a pipe included, because
    O_NONBLOCK lets the open refuse it instead of hanging.
    """
    flags = (os.O_RDWR | getattr(os, "O_CLOEXEC", 0)
             | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0))
    descriptor = -1
    keep_open = False
    try:
        descriptor = os.open(path, flags)
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise AgentDeliveryError(
            f"cannot open {purpose} {display_path(path)}: {_os_error_text(exc)}") from exc
    try:
        metadata = os.fstat(descriptor)
        if (not stat.S_ISREG(metadata.st_mode)
                or metadata.st_uid != os.getuid()
                or metadata.st_nlink != 1
                or stat.S_IMODE(metadata.st_mode) & 0o077):
            raise AgentDeliveryError(f"unsafe {purpose}: {display_path(path)}")
        keep_open = True
        return descriptor
    finally:
        if not keep_open:
            os.close(descriptor)


def _read_queue_json(
    path: str, purpose: str, *, require_private: bool, max_artifact_bytes: int | None = None,
) -> object:
    """Read one owned regular queue artifact without following a symlink."""

    if max_artifact_bytes is not None:
        return _read_bounded_queue_json(
            path, purpose, require_private=require_private,
            max_artifact_bytes=max_artifact_bytes,
        )[0]

    flags = (
        os.O_RDONLY
        | getattr(os, "O_CLOEXEC", 0)
        | getattr(os, "O_NOFOLLOW", 0)
        | getattr(os, "O_NONBLOCK", 0)
    )
    descriptor = -1
    try:
        descriptor = os.open(path, flags)
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid():
            raise AgentDeliveryError(f"unsafe {purpose}: {display_path(path)}")
        if require_private and stat.S_IMODE(metadata.st_mode) & 0o077:
            raise AgentDeliveryError(f"{purpose} is not private: {display_path(path)}")
        # Preserve the generic queue's historical unlimited mode:
        # no byte bound, but the shape bound the strict helper
        # applies, since a surrogate or a deeply nested value is
        # no more readable for being in an unbounded queue.
        with os.fdopen(descriptor, encoding="utf-8") as handle:
            descriptor = -1
            decoded = json.load(handle, parse_constant=_reject_json_constant)
        _validate_json_depth(decoded, finite=False)
        return decoded
    except AgentDeliveryError:
        raise
    except (OSError, UnicodeError, json.JSONDecodeError, ValueError, RecursionError) as exc:
        raise AgentDeliveryError(f"cannot read {purpose} {display_path(path)}: {_shown_error(exc)}") from exc
    finally:
        if descriptor >= 0:
            os.close(descriptor)


def _read_bounded_queue_json(
    path: str, purpose: str, *, require_private: bool, max_artifact_bytes: int,
) -> tuple[object, int]:
    """Read and decode exactly one stable, bounded regular file descriptor."""
    _validate_artifact_limit(max_artifact_bytes)
    flags = (
        os.O_RDONLY
        | getattr(os, "O_CLOEXEC", 0)
        | getattr(os, "O_NOFOLLOW", 0)
        | getattr(os, "O_NONBLOCK", 0)
    )
    descriptor = -1
    try:
        try:
            descriptor = os.open(path, flags)
        except OSError as exc:
            raise AgentDeliveryError(f"cannot open {purpose} {display_path(path)}: {_os_error_text(exc)}") from exc
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid():
            raise AgentDeliveryError(f"unsafe {purpose}: {display_path(path)}")
        if require_private and stat.S_IMODE(metadata.st_mode) & 0o077:
            raise AgentDeliveryError(f"{purpose} is not private: {display_path(path)}")
        if metadata.st_nlink > 1:  # 0: replaced after open, the earlier copy (#398)
            raise AgentDeliveryError(f"{purpose} must not be hard-linked: {display_path(path)}")
        if metadata.st_size > max_artifact_bytes:
            raise AgentDeliveryError(
                f"{purpose} exceeds max_artifact_bytes={max_artifact_bytes}: {display_path(path)}")
        encoded = bytearray()
        while True:
            remaining = max_artifact_bytes + 1 - len(encoded)
            if remaining <= 0:
                raise AgentDeliveryError(
                    f"{purpose} exceeds max_artifact_bytes={max_artifact_bytes}: {display_path(path)}")
            block = os.read(descriptor, min(64 << 10, remaining))
            if not block:
                break
            encoded.extend(block)
            if len(encoded) > max_artifact_bytes:
                raise AgentDeliveryError(
                    f"{purpose} exceeds max_artifact_bytes={max_artifact_bytes}: {display_path(path)}")
        final_metadata = os.fstat(descriptor)
        if (
            final_metadata.st_dev != metadata.st_dev
            or final_metadata.st_ino != metadata.st_ino
            or final_metadata.st_size != len(encoded)
            or final_metadata.st_mode != metadata.st_mode
            or final_metadata.st_uid != metadata.st_uid
            or final_metadata.st_mtime_ns != metadata.st_mtime_ns
            or final_metadata.st_nlink > 1
            or final_metadata.st_nlink not in (metadata.st_nlink, 0)
            # A rename over the file during the read moves ctime with
            # the last link; content fields above still must hold (#398).
            or (final_metadata.st_ctime_ns != metadata.st_ctime_ns
                and not (metadata.st_nlink == 1 and final_metadata.st_nlink == 0))
        ):
            raise AgentDeliveryError(f"{purpose} changed while it was read: {display_path(path)}")
        decoded = json.loads(
            bytes(encoded).decode("utf-8"),
            object_pairs_hook=_reject_duplicate_json_keys,
            parse_constant=_reject_json_constant,
        )
        _validate_json_depth(decoded)
        return decoded, len(encoded)
    except AgentDeliveryError:
        raise
    except (OSError, UnicodeError, json.JSONDecodeError, ValueError, RecursionError) as exc:
        raise AgentDeliveryError(f"cannot read {purpose} {display_path(path)}: {_shown_error(exc)}") from exc
    finally:
        if descriptor >= 0:
            os.close(descriptor)


def _prepare(root: str) -> tuple[str, str, str, str]:
    root_existed = os.path.lexists(root)
    os.makedirs(root, mode=0o700, exist_ok=True)
    _validate_private_directory(root, "queue directory", tighten=True)
    if not root_existed:
        _fsync_dir(os.path.dirname(os.path.abspath(root)))
    paths = _dirs(root)
    for path in paths:
        os.makedirs(path, mode=0o700, exist_ok=True)
        _validate_private_directory(path, "queue state directory", tighten=True)
    _fsync_dir(root)
    return paths


def _queue_directory_identity(root: str) -> tuple[int, int]:
    """Remember the private queue generation before waiting on one of its locks."""
    try:
        metadata = os.stat(root, follow_symlinks=False)
    except OSError as exc:
        raise AgentDeliveryError(f"cannot inspect queue directory {root}: {exc}") from exc
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.getuid():
        raise AgentDeliveryError(f"unsafe queue directory: {root}")
    if stat.S_IMODE(metadata.st_mode) & 0o077:
        raise AgentDeliveryError(f"queue directory is not private: {root}")
    return metadata.st_dev, metadata.st_ino


def _verify_queue_lock(
    root: str, directory_identity: tuple[int, int], path: str, descriptor: int, purpose: str,
) -> None:
    """A lock on an archived or replaced inode cannot protect the reused queue path."""
    if _queue_directory_identity(root) != directory_identity:
        raise AgentDeliveryError(f"queue directory changed while waiting for {purpose}: {display_path(root)}")
    try:
        current = os.stat(path, follow_symlinks=False)
        opened = os.fstat(descriptor)
    except OSError as exc:
        raise AgentDeliveryError(f"cannot inspect {purpose} after locking {display_path(path)}: {_os_error_text(exc)}") from exc
    for metadata in (current, opened):
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
                or stat.S_IMODE(metadata.st_mode) & 0o077):
            raise AgentDeliveryError(f"unsafe {purpose}: {display_path(path)}")
    if (current.st_dev, current.st_ino) != (opened.st_dev, opened.st_ino):
        raise AgentDeliveryError(f"{purpose} changed while waiting: {display_path(path)}")


def _atomic_policy_directory(policy: AtomicWritePolicy) -> int:
    _validate_artifact_limit(policy.max_bytes)
    parent = os.path.dirname(policy.directory)
    try:
        os.mkdir(policy.directory, 0o700)
    except FileExistsError:
        pass
    else:
        _fsync_dir(parent)
    descriptor = os.open(policy.directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        metadata = os.fstat(descriptor)
        if metadata.st_uid != os.getuid() or stat.S_IMODE(metadata.st_mode) != 0o700:
            raise AgentDeliveryError("atomic staging directory must be owned and mode 0700")
    except BaseException:
        os.close(descriptor)
        raise
    return descriptor


_MAX_ATOMIC_INTENT_BYTES = 8192
_ATOMIC_PAYLOAD = "staged.json"
_ATOMIC_PUBLISH = "publish.json"
_ATOMIC_INTENT = "intent.json"
_ATOMIC_REFUSAL_PREFIX = b"!atomic-cleanup-refusal-v1\n"
_ATOMIC_CLEANUP_PHASE = b"\n!atomic-cleanup-phase-v1\n"
_ATOMIC_CLEANUP_COMMIT = b"\n!atomic-cleanup-commit-v1\n"


def _atomic_cleanup_state(encoded: bytes) -> tuple[bytes, str]:
    """Separate original intent from bounded, content-free cleanup phases."""
    if encoded.startswith(_ATOMIC_REFUSAL_PREFIX[:1]):
        raise AgentDeliveryError(
            f"atomic cleanup interference; evidence retained (sha256={hashlib.sha256(encoded).hexdigest()})")
    index = encoded.find(_ATOMIC_CLEANUP_PHASE)
    if index >= 0:
        suffix = encoded[index + len(_ATOMIC_CLEANUP_PHASE):]
        if suffix == _ATOMIC_CLEANUP_COMMIT:
            return encoded[:index], "commit"
        if _ATOMIC_CLEANUP_COMMIT.startswith(suffix):
            return encoded[:index], "prepare"
        raise AgentDeliveryError("invalid atomic cleanup phase suffix; evidence retained")
    if b"\n!" in encoded:
        raise AgentDeliveryError(
            f"atomic cleanup interference; evidence retained (sha256={hashlib.sha256(encoded).hexdigest()})")
    return encoded, "none"


def _prepare_atomic_cleanup(
    directory: int, intent: tuple[int, os.stat_result] | None,
) -> tuple[int, os.stat_result]:
    """Durably mark cleanup before deleting anything; preserve original bytes."""
    original = b"" if intent is None else os.pread(intent[0], _MAX_ATOMIC_INTENT_BYTES, 0)
    base, state = _atomic_cleanup_state(original)
    original_size = len(original)
    if state == "commit":
        raise AgentDeliveryError("atomic cleanup is already committed")
    if len(base) + len(_ATOMIC_CLEANUP_PHASE) + len(_ATOMIC_CLEANUP_COMMIT) > _MAX_ATOMIC_INTENT_BYTES:
        raise AgentDeliveryError("atomic intent has no bounded cleanup-phase headroom")
    flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC
    descriptor = os.open(_ATOMIC_INTENT, flags | (os.O_CREAT | os.O_EXCL if intent is None else 0),
                         0o600, dir_fd=directory)
    try:
        metadata = os.fstat(descriptor)
        if intent is not None:
            _revalidate_atomic_entries((descriptor, intent[1]))
        elif (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
                or stat.S_IMODE(metadata.st_mode) != 0o600 or metadata.st_nlink != 1):
            raise AgentDeliveryError("atomic cleanup phase is not private owned evidence")
        os.lseek(descriptor, original_size, os.SEEK_SET)
        try:
            offset = 0
            while state != "prepare" and offset < len(_ATOMIC_CLEANUP_PHASE):
                written = os.write(descriptor, _ATOMIC_CLEANUP_PHASE[offset:])
                if written <= 0:
                    raise OSError("atomic cleanup phase write made no progress")
                offset += written
            os.fsync(descriptor)
            os.fsync(directory)
            prepared = os.fstat(descriptor)
            if ((prepared.st_dev, prepared.st_ino, prepared.st_mode, prepared.st_uid, prepared.st_nlink)
                    != (metadata.st_dev, metadata.st_ino, metadata.st_mode, metadata.st_uid, 1)
                    or prepared.st_size != original_size + (0 if state == "prepare" else len(_ATOMIC_CLEANUP_PHASE))):
                raise AgentDeliveryError("atomic cleanup phase changed while it was prepared")
        except BaseException:
            # Destructive cleanup has not begun. Restore the exact original
            # intent without ever replacing/removing any payload or final link.
            if intent is None:
                os.unlink(_ATOMIC_INTENT, dir_fd=directory)
            else:
                os.ftruncate(descriptor, original_size)
                os.fsync(descriptor)
            os.fsync(directory)
            raise
        return descriptor, os.fstat(descriptor)
    except BaseException:
        os.close(descriptor)
        raise


def _commit_atomic_cleanup(directory: int, phase: tuple[int, os.stat_result]) -> None:
    """Certify completed post-unlink checks, never a prediction of them."""
    _revalidate_atomic_entries(phase)
    encoded = os.pread(phase[0], _MAX_ATOMIC_INTENT_BYTES + 1, 0)
    _revalidate_atomic_entries(phase)
    if len(encoded) != phase[1].st_size:
        raise AgentDeliveryError("atomic cleanup phase size changed before commit")
    original, state = _atomic_cleanup_state(encoded)
    if state != "prepare":
        raise AgentDeliveryError("atomic cleanup has no prepared phase")
    # A partial COMMIT from a prior attempt is not authority; overwrite just
    # that suffix after the current attempt repeated every semantic check.
    offset = len(original) + len(_ATOMIC_CLEANUP_PHASE)
    os.lseek(phase[0], offset, os.SEEK_SET)
    written = 0
    while written < len(_ATOMIC_CLEANUP_COMMIT):
        count = os.write(phase[0], _ATOMIC_CLEANUP_COMMIT[written:])
        if count <= 0:
            raise OSError("atomic cleanup commit write made no progress")
        written += count
    os.ftruncate(phase[0], offset + len(_ATOMIC_CLEANUP_COMMIT))
    committed = os.fstat(phase[0])
    if ((committed.st_dev, committed.st_ino, committed.st_mode, committed.st_uid, committed.st_nlink)
            != (phase[1].st_dev, phase[1].st_ino, phase[1].st_mode, phase[1].st_uid, 1)
            or committed.st_size != offset + len(_ATOMIC_CLEANUP_COMMIT)):
        raise AgentDeliveryError("atomic cleanup certificate changed while it was written")
    os.fsync(phase[0])
    os.fsync(directory)
    exact = original + _ATOMIC_CLEANUP_PHASE + _ATOMIC_CLEANUP_COMMIT
    if os.pread(phase[0], _MAX_ATOMIC_INTENT_BYTES + 1, 0) != exact:
        raise AgentDeliveryError("atomic cleanup certificate contents changed before commit")
    _revalidate_atomic_entries((phase[0], committed))


def _atomic_entry(directory: int, name: str, limit: int) -> tuple[int, os.stat_result] | None:
    try:
        descriptor = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC,
                             dir_fd=directory)
    except FileNotFoundError:
        return None
    try:
        metadata = os.fstat(descriptor)
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid()
                or stat.S_IMODE(metadata.st_mode) != 0o600):
            raise AgentDeliveryError("atomic staging slot must be an owned mode 0600 regular file")
        if metadata.st_size > limit:
            raise AgentDeliveryError(f"atomic staging slot exceeds {limit} bytes")
        return descriptor, metadata
    except BaseException:
        os.close(descriptor)
        raise


def _atomic_relative_destination(policy: AtomicWritePolicy, path: str) -> str:
    relative = os.path.relpath(os.path.abspath(path), os.path.dirname(policy.directory))
    _validate_atomic_destination(policy, relative)
    return relative


def _validate_atomic_destination(policy: AtomicWritePolicy, relative: str) -> None:
    staging_name = os.path.basename(policy.directory)
    if (not relative or os.path.isabs(relative)
            or any(component in ("", ".", "..") for component in relative.split("/"))):
        raise AgentDeliveryError("atomic destination must remain inside its policy root")
    if (relative in (staging_name, staging_name + ".lock")
            or (relative.startswith(staging_name + "/")
                and relative != staging_name + "/audited-v1.json")):
        raise AgentDeliveryError("atomic destination overlaps staging or lock authority")


def _atomic_destination_directory(policy: AtomicWritePolicy, relative: str) -> int:
    _validate_atomic_destination(policy, relative)
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    descriptor = os.open(os.path.dirname(policy.directory), flags)
    try:
        for component in relative.split("/")[:-1]:
            child = os.open(component, flags, dir_fd=descriptor)
            os.close(descriptor)
            descriptor = child
        return descriptor
    except BaseException:
        os.close(descriptor)
        raise


def _clear_atomic_evidence(
    directory: int, *, payload: tuple[int, os.stat_result] | None,
    publish: tuple[int, os.stat_result] | None, intent: tuple[int, os.stat_result] | None,
    final: tuple[int, str, tuple[int, os.stat_result]] | None = None,
) -> None:
    """Check held inodes on both sides of every destructive cleanup boundary.

    This detects interference, not exclusion of an arbitrary same-UID actor:
    unlink changes ctime itself, and Linux offers no unlink-if-link-count syscall.
    Transient aliasing inside that syscall or after our final check cannot be
    ruled out. Cooperating writers are excluded by the atomic lock.
    """
    _revalidate_atomic_entries(payload, publish, intent, None if final is None else final[2])
    saved = b"" if intent is None else os.pread(intent[0], _MAX_ATOMIC_INTENT_BYTES, 0)
    phase = _prepare_atomic_cleanup(directory, intent)
    internal = {_ATOMIC_PAYLOAD: payload, _ATOMIC_PUBLISH: publish, _ATOMIC_INTENT: phase}
    tracked = [entry for entry in (None if final is None else final[2], payload, publish, phase)
               if entry is not None]

    def verify(unlinked: os.stat_result | None = None) -> None:
        checked: list[tuple[int, os.stat_result]] = []
        for descriptor, expected in tracked:
            current = os.fstat(descriptor)
            changed = unlinked is not None and (expected.st_dev, expected.st_ino) == (
                unlinked.st_dev, unlinked.st_ino)
            if (_atomic_stable_metadata(current) != _atomic_stable_metadata(expected)
                    or current.st_nlink != expected.st_nlink - int(changed)
                    or (not changed and current.st_ctime_ns != expected.st_ctime_ns)):
                purpose = "destination" if final is not None and descriptor == final[2][0] else "staging evidence"
                raise AgentDeliveryError(f"atomic {purpose} changed during publication or recovery cleanup")
            if final is not None and descriptor == final[2][0]:
                _verify_atomic_final(final[0], final[1], descriptor, current, links=current.st_nlink)
            checked.append((descriptor, current))
        tracked[:] = checked

    def unlink(name: str) -> None:
        entry = internal[name]
        if entry is None:
            return
        verify()
        before = os.fstat(entry[0])
        os.unlink(name, dir_fd=directory)
        verify(before)

    try:
        try:
            unlink(_ATOMIC_PUBLISH)
            unlink(_ATOMIC_PAYLOAD)
            os.fsync(directory)
            verify()
            _commit_atomic_cleanup(directory, phase)
        except BaseException as exc:
            # The durable phase is sufficient even if richer diagnostics fail
            # before their first byte. No destructive cleanup can precede it.
            if isinstance(exc, AgentDeliveryError):
                _retain_atomic_cleanup_refusal(directory, phase, tracked, saved)
            raise
        # Commit point: all data cleanup, directory fsync and semantic checks
        # succeeded with the phase still durable. Do not perform another
        # fallible semantic check after removing the last recovery evidence.
        # An unlink/fsync error may leave phase-or-absence; both are safe.
        os.unlink(_ATOMIC_INTENT, dir_fd=directory)
        os.fsync(directory)
    finally:
        os.close(phase[0])


def _retain_atomic_cleanup_refusal(
    directory: int, intent: tuple[int, os.stat_result] | None,
    entries: list[tuple[int, os.stat_result]], saved: bytes,
) -> None:
    """Keep a bounded, explicitly terminal record, even after intent unlink."""
    evidence = [{"device": metadata.st_dev, "inode": metadata.st_ino, "links": metadata.st_nlink}
                for _, metadata in entries]
    record: dict[str, object] = {"version": 1, "type": "atomic-cleanup-refusal",
                                 "reason": "inode topology changed during cleanup",
                                 "intent_sha256": hashlib.sha256(saved).hexdigest(), "evidence": evidence}
    # A refusal starts outside the JSON alphabet. Even a one-byte partial write
    # cannot be mistaken for an incomplete, safely unpublished JSON intent.
    encoded = _ATOMIC_REFUSAL_PREFIX + _serialized_json(
        record, _MAX_ATOMIC_INTENT_BYTES - len(_ATOMIC_REFUSAL_PREFIX), allow_nan=False).encode("utf-8")
    flags = os.O_WRONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK
    try:
        descriptor = os.open(_ATOMIC_INTENT, flags | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=directory)
    except FileExistsError:
        descriptor = os.open(_ATOMIC_INTENT, flags, dir_fd=directory)
        metadata = os.fstat(descriptor)
        if (intent is None or (metadata.st_dev, metadata.st_ino) != (intent[1].st_dev, intent[1].st_ino)
                or not stat.S_ISREG(metadata.st_mode) or stat.S_IMODE(metadata.st_mode) != 0o600
                or metadata.st_uid != os.getuid() or metadata.st_nlink != 1
                or metadata.st_size > _MAX_ATOMIC_INTENT_BYTES):
            os.close(descriptor)
            os.fsync(directory)
            raise AgentDeliveryError("atomic cleanup refusal could not replace changed intent evidence")
    try:
        os.fchmod(descriptor, 0o600)
        offset = 0
        while offset < len(encoded):
            written = os.write(descriptor, encoded[offset:])
            if written <= 0:
                raise OSError("atomic cleanup refusal write made no progress")
            offset += written
        # Write the non-JSON prefix before truncation: an interrupted overwrite
        # must not turn a refusal into an empty, recoverable partial intent.
        os.ftruncate(descriptor, len(encoded))
        os.fsync(descriptor)
        os.fsync(directory)
    finally:
        os.close(descriptor)


def _discard_unpublished_atomic(
    directory: int, policy: AtomicWritePolicy,
    payload_identity: os.stat_result, intent_identity: os.stat_result,
) -> None:
    """Discard a definite EEXIST attempt without inspecting its destination."""
    entries: list[tuple[int, os.stat_result]] = []
    try:
        for name, expected, limit in (
            (_ATOMIC_PAYLOAD, payload_identity, policy.max_bytes),
            (_ATOMIC_INTENT, intent_identity, _MAX_ATOMIC_INTENT_BYTES),
        ):
            entry = _atomic_entry(directory, name, limit)
            if entry is None:
                raise AgentDeliveryError("unpublished atomic evidence is missing")
            entries.append(entry)
            actual = entry[1]
            if (actual.st_dev != expected.st_dev or actual.st_ino != expected.st_ino
                    or actual.st_size != expected.st_size or actual.st_nlink != 1
                    or actual.st_mtime_ns != expected.st_mtime_ns
                    or actual.st_ctime_ns != expected.st_ctime_ns):
                raise AgentDeliveryError("unpublished atomic evidence changed")
        _revalidate_atomic_entries(*entries)
        _clear_atomic_evidence(directory, payload=entries[0], publish=None, intent=entries[1])
    finally:
        for entry in entries:
            os.close(entry[0])


def _revalidate_atomic_entries(*entries: tuple[int, os.stat_result] | None) -> None:
    """Recheck held inode authority after intent reads or destination fsync."""
    for entry in entries:
        if entry is None:
            continue
        current, expected = os.fstat(entry[0]), entry[1]
        if (current.st_dev != expected.st_dev or current.st_ino != expected.st_ino
                or current.st_mode != expected.st_mode or current.st_uid != expected.st_uid
                or current.st_size != expected.st_size or current.st_nlink != expected.st_nlink
                or current.st_mtime_ns != expected.st_mtime_ns or current.st_ctime_ns != expected.st_ctime_ns):
            raise AgentDeliveryError("atomic staging evidence changed during recovery")


def _atomic_stable_metadata(metadata: os.stat_result) -> tuple[int, ...]:
    return (metadata.st_dev, metadata.st_ino, metadata.st_mode, metadata.st_uid,
            metadata.st_size, metadata.st_mtime_ns)


def _verify_atomic_final(
    target: int, name: str, descriptor: int, expected: os.stat_result, *,
    links: int, stable_ctime: bool = True,
) -> os.stat_result:
    current = os.fstat(descriptor)
    named = os.stat(name, dir_fd=target, follow_symlinks=False)
    if (_atomic_stable_metadata(current) != _atomic_stable_metadata(expected)
            or current.st_nlink != links
            or (stable_ctime and current.st_ctime_ns != expected.st_ctime_ns)
            or _atomic_stable_metadata(named) != _atomic_stable_metadata(current)
            or named.st_nlink != current.st_nlink or named.st_ctime_ns != current.st_ctime_ns):
        raise AgentDeliveryError("atomic destination changed during publication or recovery")
    return current


def _recover_atomic_slot(directory: int, policy: AtomicWritePolicy) -> None:
    payload = publish = intent = final_entry = None
    target = -1
    try:
        payload = _atomic_entry(directory, _ATOMIC_PAYLOAD, policy.max_bytes)
        publish = _atomic_entry(directory, _ATOMIC_PUBLISH, policy.max_bytes)
        intent = _atomic_entry(directory, _ATOMIC_INTENT, _MAX_ATOMIC_INTENT_BYTES)
        if intent is None:
            if publish is not None or (payload is not None and payload[1].st_nlink != 1):
                raise AgentDeliveryError("atomic staging hardlink has no durable destination intent")
            if payload is not None:
                # No publication was authorized before the durable intent.
                # Seal intent absence before removing the last payload name;
                # this also completes a retried partial-intent cleanup.
                os.fsync(directory)
                _revalidate_atomic_entries(payload)
                _clear_atomic_evidence(directory, payload=payload, publish=None, intent=None)
            return
        if intent[1].st_nlink != 1:
            raise AgentDeliveryError("atomic destination intent must not be hard-linked")
        encoded = bytearray()
        while block := os.read(intent[0], min(8192, _MAX_ATOMIC_INTENT_BYTES + 1 - len(encoded))):
            encoded.extend(block)
            if len(encoded) > _MAX_ATOMIC_INTENT_BYTES:
                raise AgentDeliveryError("atomic destination intent exceeds its byte limit")
        final_intent = os.fstat(intent[0])
        if (len(encoded) != intent[1].st_size or final_intent.st_size != len(encoded)
                or final_intent.st_mtime_ns != intent[1].st_mtime_ns
                or final_intent.st_ctime_ns != intent[1].st_ctime_ns
                or final_intent.st_mode != intent[1].st_mode
                or final_intent.st_uid != intent[1].st_uid or final_intent.st_nlink != 1):
            raise AgentDeliveryError("atomic destination intent changed while it was read")
        original_intent, cleanup_state = _atomic_cleanup_state(bytes(encoded))
        if cleanup_state == "commit":
            if payload is not None or publish is not None:
                raise AgentDeliveryError("committed atomic cleanup still has internal payload links")
            _revalidate_atomic_entries(intent)
            os.unlink(_ATOMIC_INTENT, dir_fd=directory)
            os.fsync(directory)
            return
        try:
            document: object = json.loads(original_intent, object_pairs_hook=_reject_duplicate_json_keys,
                                          parse_constant=_reject_json_constant)
        except (ValueError, UnicodeError, RecursionError) as exc:
            _revalidate_atomic_entries(payload, publish)
            if payload is not None and payload[1].st_nlink == 1 and publish is None:
                # A partially written intent cannot authorize publication, and
                # this exact single-link payload has no published final name.
                # Establish durable cleanup authority even for a partial
                # original intent, before removing the last payload name.
                _clear_atomic_evidence(directory, payload=payload, publish=None, intent=intent)
                return
            if cleanup_state == "prepare":
                raise AgentDeliveryError("atomic cleanup interference; evidence retained: no trusted anchor") from exc
            raise AgentDeliveryError("invalid atomic destination intent; recovery evidence retained") from exc
        fields = {"version", "destination", "operation", "device", "inode", "directory_device", "directory_inode"}
        if not isinstance(document, dict) or set(document) != fields:
            raise AgentDeliveryError("invalid atomic destination intent fields")
        relative = document.get("destination")
        if (document.get("version") != 1 or type(document.get("version")) is not int
                or document.get("operation") not in ("create", "replace") or not isinstance(relative, str)
                or any(type(document.get(key)) is not int or document[key] < 0 for key in (
                    "device", "inode", "directory_device", "directory_inode"))):
            raise AgentDeliveryError("invalid atomic destination intent authority")
        target = _atomic_destination_directory(policy, relative)
        target_info = os.fstat(target)
        if (target_info.st_dev, target_info.st_ino) != (document["directory_device"], document["directory_inode"]):
            raise AgentDeliveryError("atomic destination directory identity changed")
        identity = (document["device"], document["inode"])
        for entry in (payload, publish):
            if entry is not None and (entry[1].st_dev, entry[1].st_ino) != identity:
                raise AgentDeliveryError("atomic staging payload identity does not match intent")
        try:
            final = os.stat(relative.split("/")[-1], dir_fd=target, follow_symlinks=False)
        except FileNotFoundError:
            final = None
        matched = final is not None and (final.st_dev, final.st_ino) == identity
        expected_links = int(payload is not None) + int(publish is not None) + int(matched)
        if any(entry is not None and entry[1].st_nlink != expected_links for entry in (payload, publish)):
            raise AgentDeliveryError("atomic staging payload has unrelated hardlinks")
        if matched:
            assert final is not None
            if (not stat.S_ISREG(final.st_mode) or final.st_uid != os.getuid()
                    or stat.S_IMODE(final.st_mode) != 0o600):
                raise AgentDeliveryError("atomic destination is not an owned mode 0600 regular file")
            if final.st_nlink != expected_links:
                raise AgentDeliveryError("atomic destination has unrelated hardlinks")
            name = relative.split("/")[-1]
            final_entry = _atomic_entry(target, name, policy.max_bytes)
            if final_entry is None:
                raise AgentDeliveryError("atomic destination disappeared during recovery")
            _verify_atomic_final(target, name, final_entry[0], final, links=expected_links)
            # Replaying a visible final is not a durability acknowledgment.
            # This fsync must succeed before readers/adoption can proceed.
            os.fsync(target)
            _verify_atomic_final(target, name, final_entry[0], final_entry[1], links=expected_links)
        # An unrelated old destination proves this payload was not published.
        # Its type/mode/link count is not ours to validate or alter; only the
        # intent-owned internal names are discarded in that case.
        # An intent-only unmatched state from older writers has no surviving
        # inode authority to prove that cleanup did not leak an external alias.
        # Do not erase it merely because current writers use a typed phase.
        if not matched and payload is None and publish is None:
            raise AgentDeliveryError("atomic cleanup interference; evidence retained: no trusted payload links")
        # A publish-only inode is also owned evidence: without a successful
        # directory fsync, crash persistence need not retain unlink order.
        _revalidate_atomic_entries(payload, publish, intent)
        _clear_atomic_evidence(
            directory, payload=payload, publish=publish, intent=intent,
            final=None if final_entry is None else (target, relative.split("/")[-1], final_entry))
    finally:
        if target >= 0:
            os.close(target)
        for entry in (payload, publish, intent, final_entry):
            if entry is not None:
                os.close(entry[0])


@contextmanager
def atomic_write_recovery(policy: AtomicWritePolicy) -> Iterator[None]:
    """Recover only the fixed owned slot and exclude writers until exit.

    A crash can leave its final name linked to this slot. Fsyncing the intended
    destination before removing evidence restores its single-link invariant without
    relaxing readers' refusal of unrelated hardlinks. No directory is scanned.
    Callers holding another writer lock acquire that lock before this one.

    Detected cleanup interference leaves a bounded, versioned refusal record
    in the intent slot, including when that slot has to be reconstructed. The
    record contains inode identities and a digest, not payload text, and is
    never automatically cleared. The checks do not exclude an uncooperative
    same-UID actor: transient link changes within our own unlink's ctime update,
    or changes after the final check, cannot be atomically ruled out on Linux.
    A typed cleanup phase is fsynced before any internal payload unlink. A
    PREPARE recovery needs a surviving trusted payload, publication or final
    anchor. The no-anchor window after last unlink but before durable COMMIT
    is irreducibly ambiguous and requires offline inspection. COMMIT follows
    post-unlink checks and cleanup fsync, and permits intent-only recovery.
    Phase unlink is the commit point, after all semantic checks; only a final
    directory fsync follows it. Same-UID interference after the last check is
    outside this protocol, not a condition that can safely be detected later.
    """
    policy = AtomicWritePolicy(os.path.abspath(policy.directory), policy.max_bytes)
    lock = _open_private_lock(policy.directory + ".lock", "atomic staging lock")
    directory = -1
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        directory = _atomic_policy_directory(policy)
        _recover_atomic_slot(directory, policy)
        yield
    finally:
        if directory >= 0:
            os.close(directory)
        os.close(lock)


def _atomic_json_staged(
    path: str, document: dict[str, object], policy: AtomicWritePolicy, *,
    create: bool, max_artifact_bytes: int | None,
) -> None:
    relative = _atomic_relative_destination(policy, path)
    lock = _open_private_lock(policy.directory + ".lock", "atomic staging lock")
    directory = target = staged = intent = -1
    final_entry = payload_entry = intent_entry = None
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        directory = _atomic_policy_directory(policy)
        _recover_atomic_slot(directory, policy)
        limit = policy.max_bytes if max_artifact_bytes is None else min(policy.max_bytes, max_artifact_bytes)
        serialized = _serialized_json(document, limit, allow_nan=not create).encode("utf-8")
        target = _atomic_destination_directory(policy, relative)
        target_metadata = os.fstat(target)
        if target_metadata.st_dev != os.fstat(directory).st_dev:
            raise AgentDeliveryError("atomic staging and destination must share a filesystem")
        staged = os.open("staged.json", os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
                         0o600, dir_fd=directory)
        os.fchmod(staged, 0o600)
        offset = 0
        while offset < len(serialized):
            written = os.write(staged, serialized[offset:])
            if written <= 0:
                raise OSError("atomic staging write made no progress")
            offset += written
        os.fsync(staged)
        metadata = os.fstat(staged)
        os.close(staged)
        staged = -1
        intent_document: dict[str, object] = {
            "version": 1, "destination": relative, "operation": "create" if create else "replace",
            "device": metadata.st_dev, "inode": metadata.st_ino,
            "directory_device": target_metadata.st_dev, "directory_inode": target_metadata.st_ino,
        }
        encoded_intent = _serialized_json(
            intent_document, _MAX_ATOMIC_INTENT_BYTES - len(_ATOMIC_CLEANUP_PHASE) - len(_ATOMIC_CLEANUP_COMMIT),
            allow_nan=False).encode("utf-8")
        intent = os.open(_ATOMIC_INTENT, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
                         0o600, dir_fd=directory)
        os.fchmod(intent, 0o600)
        offset = 0
        while offset < len(encoded_intent):
            written = os.write(intent, encoded_intent[offset:])
            if written <= 0:
                raise OSError("atomic intent write made no progress")
            offset += written
        os.fsync(intent)
        intent_metadata = os.fstat(intent)
        os.close(intent)
        intent = -1
        os.fsync(directory)
        name = os.path.basename(path)
        if create:
            try:
                os.link("staged.json", name, src_dir_fd=directory, dst_dir_fd=target, follow_symlinks=False)
            except FileExistsError:
                # EEXIST proves this syscall installed no final link. Do not
                # retain rejected submission text in the staging slot. Other
                # failures may follow a successful link and retain recovery
                # evidence, as do destination-fsync failures below.
                _discard_unpublished_atomic(directory, policy, metadata, intent_metadata)
                raise
        else:
            os.link(_ATOMIC_PAYLOAD, _ATOMIC_PUBLISH, src_dir_fd=directory, dst_dir_fd=directory,
                    follow_symlinks=False)
            os.replace(_ATOMIC_PUBLISH, name, src_dir_fd=directory, dst_dir_fd=target)
        final_entry = _atomic_entry(target, name, limit)
        if final_entry is None:
            raise AgentDeliveryError("atomic destination disappeared during publication")
        _verify_atomic_final(target, name, final_entry[0], metadata, links=2, stable_ctime=False)
        os.fsync(target)
        _verify_atomic_final(target, name, final_entry[0], final_entry[1], links=2)
        payload_entry = _atomic_entry(directory, _ATOMIC_PAYLOAD, limit)
        intent_entry = _atomic_entry(directory, _ATOMIC_INTENT, _MAX_ATOMIC_INTENT_BYTES)
        if payload_entry is None or intent_entry is None:
            raise AgentDeliveryError("atomic publication evidence disappeared before cleanup")
        _verify_atomic_final(directory, _ATOMIC_PAYLOAD, payload_entry[0], final_entry[1], links=2)
        _revalidate_atomic_entries((intent_entry[0], intent_metadata))
        _clear_atomic_evidence(
            directory, payload=payload_entry, publish=None, intent=intent_entry,
            final=(target, name, final_entry))
    finally:
        for entry in (final_entry, payload_entry, intent_entry):
            if entry is not None:
                os.close(entry[0])
        for descriptor in (staged, intent, target, directory, lock):
            if descriptor >= 0:
                os.close(descriptor)


def _masked_os_error(exc: OSError, path: str) -> OSError:
    """The same failure with a token-free file name, for printed errors."""
    if exc.errno is None:
        return exc
    return OSError(exc.errno, exc.strerror or "atomic write failed", display_path(path))


def _atomic_json(
    path: str, document: dict[str, object], *, max_artifact_bytes: int | None = None,
) -> None:
    try:
        _atomic_json_unmasked(path, document, max_artifact_bytes=max_artifact_bytes)
    except OSError as exc:
        raise _masked_os_error(exc, path) from exc


def _atomic_json_unmasked(
    path: str, document: dict[str, object], *, max_artifact_bytes: int | None = None,
) -> None:
    policy = _ACTIVE_ATOMIC_POLICY.get()
    if policy is not None:
        _atomic_json_staged(path, document, policy, create=False, max_artifact_bytes=max_artifact_bytes)
        return
    serialized = None if max_artifact_bytes is None else _serialized_json(document, max_artifact_bytes)
    parent = os.path.dirname(path)
    temporary = ""
    try:
        with tempfile.NamedTemporaryFile("w", encoding="utf-8", dir=parent, prefix=".message.", delete=False) as handle:
            temporary = handle.name
            os.fchmod(handle.fileno(), 0o600)
            if serialized is None:
                json.dump(document, handle, indent=2, sort_keys=True)
                handle.write("\n")
            else:
                handle.write(serialized)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
        _fsync_dir(parent)
    finally:
        if temporary:
            try:
                os.unlink(temporary)
            except FileNotFoundError:
                pass


def _atomic_json_create(
    path: str, document: dict[str, object], *, max_artifact_bytes: int | None = None,
) -> None:
    """Durably create one JSON artifact without replacing an existing name."""
    try:
        _atomic_json_create_unmasked(path, document, max_artifact_bytes=max_artifact_bytes)
    except OSError as exc:
        raise _masked_os_error(exc, path) from exc


def _atomic_json_create_unmasked(
    path: str, document: dict[str, object], *, max_artifact_bytes: int | None = None,
) -> None:
    """Durably create one JSON artifact without replacing an existing name."""

    policy = _ACTIVE_ATOMIC_POLICY.get()
    if policy is not None:
        _atomic_json_staged(path, document, policy, create=True, max_artifact_bytes=max_artifact_bytes)
        return

    serialized = None if max_artifact_bytes is None else _serialized_json(document, max_artifact_bytes, allow_nan=False)
    parent = os.path.dirname(path)
    temporary = ""
    try:
        with tempfile.NamedTemporaryFile(
            "w", encoding="utf-8", dir=parent, prefix=".message.", delete=False
        ) as handle:
            temporary = handle.name
            os.fchmod(handle.fileno(), 0o600)
            if serialized is None:
                json.dump(document, handle, indent=2, sort_keys=True, allow_nan=False)
                handle.write("\n")
            else:
                handle.write(serialized)
            handle.flush()
            os.fsync(handle.fileno())
        os.link(temporary, path, follow_symlinks=False)
        os.unlink(temporary)
        temporary = ""
        _fsync_dir(parent)
    finally:
        if temporary:
            try:
                os.unlink(temporary)
            except FileNotFoundError:
                pass


def enqueue(
    root: str, text: str, *, message_id: str | None = None, max_artifact_bytes: int | None = None,
    atomic_policy: AtomicWritePolicy | None = None,
    recipient_agent: str | None = None, recipient_token: str | None = None,
    sender_agent: str | None = None, delivery_order: DeliveryOrder | None = None,
    no_derived_sender: bool = False,
) -> str:
    """Persist a prompt, optionally limiting each serialized artifact's UTF-8 bytes.

    The limit is checked before creating a temporary file. None leaves sizes and
    diagnostics unrestricted. Use ``queue_artifact_reservation_bytes`` to allow
    for subsequent delivery updates as well as this initial write. The prompt
    is ordinary: a producer sending anything else calls the private
    ``_enqueue_kind``, so nothing inherits a kind by silence.
    """
    return _enqueue_kind(
        root, text, send_kind="ordinary", message_id=message_id,
        max_artifact_bytes=max_artifact_bytes, atomic_policy=atomic_policy,
        recipient_agent=recipient_agent, recipient_token=recipient_token,
        sender_agent=sender_agent, delivery_order=delivery_order,
        no_derived_sender=no_derived_sender)


def _enqueue_kind(
    root: str, text: str, *, send_kind: str, message_id: str | None = None,
    max_artifact_bytes: int | None = None,
    atomic_policy: AtomicWritePolicy | None = None,
    recipient_agent: str | None = None, recipient_token: str | None = None,
    sender_agent: str | None = None, delivery_order: DeliveryOrder | None = None,
    no_derived_sender: bool = False,
) -> str:
    """`enqueue` for a prompt an internal producer has classified."""
    with atomic_write_policy(atomic_policy):
        return _enqueue(
            root, text, message_id=message_id, serialize=True,
            send_kind=send_kind, max_artifact_bytes=max_artifact_bytes,
            recipient_agent=recipient_agent, recipient_token=recipient_token,
            sender_agent=sender_agent, delivery_order=delivery_order,
            no_derived_sender=no_derived_sender,
        )


def _answer_existing_queue_only(
    root: str, message_id: str, existing: tuple[str, dict[str, object] | None, str], *,
    max_artifact_bytes: int | None,
) -> QueueResult:
    """The queue-only answer for a same-id resend: the existing state (#2874)."""
    state, document, filing = existing
    if state == "delivered":
        _settle_processed_copies(root, message_id, max_artifact_bytes)
        return QueueResult(message_id, (message_id,), (), (), None, "delivered")
    if state == "pending":
        return QueueResult(message_id, (), (), (message_id,), None, "pending")
    if state == "inflight":
        raise AgentPending(
            f"message {message_id} is already in flight: a drain is typing it now; "
            "nothing new was queued",
            message_id=message_id,
            artifact=os.path.join(root, "inflight", f"{message_id}.json"),
            still_queued=True,
        )
    if state == "cancelled" and document is not None:
        raise AgentDeliveryError(
            f"message {message_id} was set aside untyped "
            f"({document.get('cancel_reason')}: {document.get('cancel_detail')}); "
            f"it is retained under {root}/cancelled and nothing new was queued"
        )
    assert document is not None
    raise _failed_existing_error(filing, message_id, document, None, max_artifact_bytes)


def queue_only(
    root: str, target: Target, text: str, *, message_id: str | None = None,
    supersede_key: str | None = None,
    max_artifact_bytes: int | None = None, atomic_policy: AtomicWritePolicy | None = None,
    recipient_agent: str | None = None, recipient_token: str | None = None,
    sender_agent: str | None = None, delivery_order: DeliveryOrder | None = None,
    no_derived_sender: bool = False,
) -> QueueResult:
    """Queue one prompt and return at once, without draining it (#746 restore-im-back).

    A coordinator message must never sit inside a send for minutes while its
    target is mid-turn: the prompt is durable in the queue the moment this
    returns, and the next drain types it. The outcome is always ``pending``.
    """
    with atomic_write_policy(atomic_policy):
        _bind_queue(
            root, target, max_artifact_bytes=max_artifact_bytes,
            allow_legacy_workspace_binding=True,
        )
        # A same-id resend answers the existing prompt's definite state and
        # queues nothing new (#2874). A failed filing is answered as filed
        # here; the managed queue path rechecks its arrival first.
        if message_id is not None:
            existing = existing_id(root, message_id, max_artifact_bytes=max_artifact_bytes)
            if existing is not None:
                return _answer_existing_queue_only(
                    root, message_id, existing, max_artifact_bytes=max_artifact_bytes)
        superseded: list[str] = []
        enqueue_kwargs: dict[str, object] = {}
        if supersede_key is not None:
            enqueue_kwargs = {"supersede_key": supersede_key, "superseded_out": superseded}
        identifier = _enqueue(
            root, text, message_id=message_id,
            serialize=message_id is not None or supersede_key is not None
            or delivery_order is not None,
            send_kind="ordinary",
            max_artifact_bytes=max_artifact_bytes,
            recipient_agent=recipient_agent, recipient_token=recipient_token,
            sender_agent=sender_agent, delivery_order=delivery_order,
            no_derived_sender=no_derived_sender,
            **enqueue_kwargs,  # type: ignore[arg-type]
        )
        return QueueResult(
            message_id=identifier, delivered=(), quarantined=(),
            pending=(identifier,), blocked=None, outcome="pending",
            superseded=tuple(superseded),
        )


def validate_supersede_key(key: str) -> None:
    """Require a valid supersede key: 1-255 bytes, no control characters (#1156)."""
    encoded = key.encode("utf-8")
    if not encoded or len(encoded) > 255 or any(byte < 0x20 or byte == 0x7F for byte in encoded):
        raise AgentDeliveryError(
            "supersede key must be 1-255 bytes with no control characters"
        )


def _supersede_pending(
    root: str, inbox: str, *, key: str, new_id: str, max_artifact_bytes: int | None,
) -> list[str]:
    """Set aside every still-pending inbox prompt carrying ``key`` (#1156).

    The caller holds the delivery lock, so no drain moves items meanwhile.
    Replaced prompts move to ``cancelled/`` stamped ``superseded`` with
    ``superseded_by`` naming the new prompt, exactly as the Rust edition
    records them; delivered history and composer-stranded prompts
    (``stranded_at`` / ``paste_started_at``) are never touched. Returns the
    replaced identifiers, oldest first.
    """
    matches: list[tuple[float, str, dict[str, object]]] = []
    try:
        names = sorted(os.listdir(inbox))
    except OSError:
        return []
    for name in names:
        if not name.endswith(".json"):
            continue
        path = os.path.join(inbox, name)
        try:
            if not stat.S_ISREG(os.lstat(path).st_mode):
                continue
            with open(path, encoding="utf-8") as handle:
                document = json.load(handle)
            _validate_json_depth(document, finite=False)
        except (OSError, ValueError, RecursionError):
            continue
        if not isinstance(document, dict) or document.get("supersede_key") != key:
            continue
        if document.get("id") == new_id:
            continue
        if document.get("stranded_at") is not None or document.get("paste_started_at") is not None:
            continue
        queued_at = document.get("queued_at")
        matches.append((
            float(queued_at) if isinstance(queued_at, (int, float)) else float("inf"),
            path,
            document,
        ))
    if not matches:
        return []
    matches.sort(key=lambda item: item[0])
    cancelled = os.path.join(root, "cancelled")
    os.makedirs(cancelled, mode=0o700, exist_ok=True)
    _validate_private_directory(cancelled, "queue state directory", tighten=True)
    superseded: list[str] = []
    for _queued_at, path, document in matches:
        identifier = document.get("id")
        if not isinstance(identifier, str):
            identifier = os.path.basename(path)[:-5]
        document = dict(document)
        for field in ("possibly_submitted", "inflight_at", "paste_tracking",
                      "inflight_from", "paste_started_at"):
            document.pop(field, None)
        document["delivery_state"] = "cancelled"
        document["cancel_reason"] = "superseded"
        document["cancel_detail"] = f"superseded by {new_id}"
        document["cancelled_at"] = time.time()
        document["superseded_by"] = new_id
        _atomic_json(path, document, max_artifact_bytes=max_artifact_bytes)
        _transition(
            path, os.path.join(cancelled, os.path.basename(path)),
            max_artifact_bytes=max_artifact_bytes,
        )
        # A tombstone for the replaced prompt may have no work left
        # now; a live duplicate or a barrier filing keeps it.
        _consume_spent_tombstone(root, os.path.basename(path))
        superseded.append(identifier)
    return superseded


def _enqueue(
    root: str,
    text: str,
    *,
    message_id: str | None,
    serialize: bool,
    send_kind: str,
    supersede_key: str | None = None,
    superseded_out: list[str] | None = None,
    max_artifact_bytes: int | None = None,
    deadline_end: float | None = None,
    recipient_agent: str | None = None, recipient_token: str | None = None,
    sender_agent: str | None = None, delivery_order: DeliveryOrder | None = None,
    no_derived_sender: bool = False, internal: bool = False,
) -> str:
    identifier, superseded = _enqueue_outcome(
        root, text, message_id=message_id, serialize=serialize,
        send_kind=send_kind, supersede_key=supersede_key,
        max_artifact_bytes=max_artifact_bytes,
        deadline_end=deadline_end,
        recipient_agent=recipient_agent, recipient_token=recipient_token,
        sender_agent=sender_agent, delivery_order=delivery_order,
        no_derived_sender=no_derived_sender, internal=internal,
    )
    if superseded_out is not None:
        superseded_out.extend(superseded)
    return identifier


def _enqueue_outcome(
    root: str,
    text: str,
    *,
    message_id: str | None,
    serialize: bool,
    send_kind: str,
    supersede_key: str | None = None,
    max_artifact_bytes: int | None = None,
    deadline_end: float | None = None,
    recipient_agent: str | None = None, recipient_token: str | None = None,
    sender_agent: str | None = None, delivery_order: DeliveryOrder | None = None,
    no_derived_sender: bool = False, internal: bool = False,
) -> tuple[str, list[str]]:
    # The one choke point every queue document this module writes
    # passes: the kind is validated before anything is created.
    send_kind = _validated_send_kind(send_kind)
    max_artifact_bytes = _effective_artifact_limit(max_artifact_bytes)
    if not text:
        raise AgentDeliveryError("message must not be empty")
    if supersede_key is not None:
        validate_supersede_key(supersede_key)
        if not serialize:
            raise AgentDeliveryError("supersede key requires a serialized enqueue")
    if delivery_order is not None and supersede_key is not None:
        # The order belongs on an ordinary inbox item, where both
        # editions can drain it. This edition writes no deadline or
        # raw slash provenance, so a supersede key is the one
        # combination it can be asked for, and it's refused rather
        # than quietly filing the teaching where it could never land.
        raise AgentDeliveryError(
            "a delivery_order item stays in inbox/: it cannot also carry not_after, "
            "a supersede key or raw slash provenance")
    if not internal:
        # Agentctl's own journal work queues beside a waiting
        # tombstone or a proved slash command, as the Rust edition
        # queues it: writing the notice a contended cancel's
        # tombstone stands beside types nothing, and this edition's
        # drain still refuses the queue afterwards. Refusing the
        # enqueue instead left the revive journal standing on the
        # very escape its error had named.
        _refuse_queue_lanes(root)
    inbox, inflight, processed, failed = _prepare(root)
    identifier = f"{time.time_ns():020d}-{os.getpid()}" if message_id is None else message_id
    if _MESSAGE_ID.fullmatch(identifier) is None:
        raise AgentDeliveryError(
            "message id must be 1-255 ASCII letters, digits, dots, underscores, or hyphens "
            "and must start with a letter or digit"
        )
    filename = f"{identifier}.json"
    path = os.path.join(inbox, filename)
    descriptor = -1
    took_delivery = False
    try:
        if serialize:
            directory_identity = _queue_directory_identity(root)
            lock_path = os.path.join(root, ".delivery.lock")
            descriptor = _open_private_lock(lock_path, "queue delivery lock")
            took_delivery = _acquire_flock_bounded(
                descriptor, deadline=deadline_end, sleep=time.sleep,
                monotonic=time.monotonic, purpose="queue delivery lock",
            )
            _verify_queue_lock(root, directory_identity, lock_path, descriptor, "queue delivery lock")
        # A prompt the Rust edition set aside (or still holds in its second inbox) keeps its
        # identifier, so re-queueing it here can never type it a second time.
        lanes = tuple(os.path.join(root, lane) for lane in ("inbox.v2", "cancelled"))
        if any(os.path.lexists(os.path.join(directory, filename))
               for directory in (inbox, inflight, processed, failed, *lanes)):
            raise AgentDeliveryError(f"message id already exists: {identifier}")
        document: dict[str, object] = {
            "id": identifier,
            "text": text,
            "queued_at": time.time(),
            "delivery_attempts": 0,
            "send_kind": send_kind,
        }
        if supersede_key is not None:
            document["supersede_key"] = supersede_key
        # The recipient and sender, recorded at enqueue (#2874): additive fields an
        # older reader carries and never acts on. The generation is a marker only.
        if recipient_agent is not None:
            document["recipient_agent"] = recipient_agent
        if recipient_token is not None:
            document["recipient_token"] = token_marker(recipient_token)
        # Agentctl's own words mustn't borrow the shell that happened
        # to queue them, much as a raw slash command's sender is only
        # ever the explicit one.
        stamped_sender = sender_agent or (None if no_derived_sender else _stamped_sender(text))
        if stamped_sender is not None:
            document["sender_agent"] = stamped_sender
        if delivery_order is not None:
            # A malformed order is refused at enqueue, where its
            # writer can learn of it; the drain still files one it
            # finds on disk, because no enqueue check can see those.
            document[DELIVERY_ORDER] = _delivery_order_document(delivery_order, identifier)
        try:
            _atomic_json_create(
                path,
                document,
                max_artifact_bytes=max_artifact_bytes,
            )
        except FileExistsError as exc:
            raise AgentDeliveryError(f"message id already exists: {identifier}") from exc
        # The new prompt is durable before anything is set aside, so a failure
        # here can duplicate a notice but never lose one; the delivery lock
        # (serialize, required above) keeps a drain from typing either copy.
        superseded: list[str] = []
        if supersede_key is not None:
            superseded = _supersede_pending(
                root, inbox, key=supersede_key, new_id=identifier,
                max_artifact_bytes=max_artifact_bytes,
            )
    finally:
        if descriptor >= 0:
            _release_flock(descriptor, took_delivery)
            os.close(descriptor)
    return identifier, superseded


@dataclass(frozen=True)
class InternalQueueItem:
    """One item of agentctl's own work, queued beside its pair.

    Every item names its own ``send_kind``, because a pair isn't one
    prompt: the teaching behind a slash brief is an orientation and
    the brief beside it is the work, so no single kind for the whole
    call could say both. It's keyword-only and has no default, so
    a producer can't inherit a kind by silence, and the positional
    fields keep the positions they had.
    """

    id: str
    text: str
    delivery_order: DeliveryOrder | None = None
    sender_agent: str | None = None
    no_derived_sender: bool = False
    send_kind: str = field(kw_only=True)


def _internal_item_standing(
    root: str, item: InternalQueueItem, max_artifact_bytes: int | None,
) -> bool:
    """Whether ``item`` already stands as itself, for a journal rerun.

    Only an exact pending, inflight or processed copy counts, beside one
    an operator cancelled. A failed copy errors: carrying a queue in
    behind a teaching that didn't land is what the order prevents, and a
    journal standing with a clear error beats a held queue with no record
    of why the revive didn't finish.
    """
    paths = _queue_copy_paths(root, item.id)
    if not paths:
        return False
    try:
        copies = _queue_copies_for(root, item.id, max_artifact_bytes)
    except _CopyIdMismatch:
        raise
    except AgentDeliveryError:
        # A lone torn archive stays forensic; a duplicate refuses.
        if len(paths) == 1 and _is_archive_copy(paths[0][1]):
            return False
        raise
    # Every copy counts here, any archive included, and the set
    # merges for identity before its state is chosen: a processed
    # copy beside a filing is standing (the caller settles the pair),
    # where counting phases used to refuse the rerun outright.
    _merge_queue_copies(item.id, copies)
    found = _copies_state(item.id, copies, any_filing=True)
    assert found is not None
    state, document, path = found
    if document.get("id") != item.id:
        raise AgentDeliveryError(f"queue artifact {path} contains a different message id")
    if ((state == "cancelled" and document.get("cancel_reason") == "cancelled")
            or (state == "failed" and _barrier_rank(document, item.id) is not None
                and _failed_barrier_released(root, item.id, document))):
        return True
    phase = {"delivered": "processed"}.get(state, state)
    text_matches = (document.get("raw_text") or document.get("text")) == item.text
    order, problem = _parsed_delivery_order(document, item.id)
    order_matches = problem is None and order == item.delivery_order
    wrong_lane = (item.delivery_order is not None and os.path.isfile(
        os.path.join(root, "inbox.v2", f"{item.id}.json")))
    if not text_matches or not order_matches or wrong_lane:
        what = ("its delivery order in inbox.v2/, where only one edition can drain it"
                if wrong_lane else "different text" if not text_matches
                else "a different delivery order")
        raise AgentDeliveryError(
            f"internal queue item {item.id} already stands {phase} with {what}, so "
            "nothing of this internal work was queued; restore the standing copy, "
            "or remove it if this build's copy should win, since cancelling it "
            "would do without it rather than replace it")
    if state in ("pending", "inflight", "delivered"):
        return True
    if state == "failed":
        # Only a barrier can be cancelled out of failed/; an ordinary
        # filing answers too late, so don't offer it.
        escape = ("; otherwise cancel it with the Rust edition's cancel verb to "
                  "release the queue and do without it"
                  if _barrier_rank(document, item.id) is not None
                  else "; otherwise clear the filing by hand")
        raise AgentDeliveryError(
            f"internal queue item {item.id} is filed failed "
            f"({document.get('delivery_error') or 'no error recorded'}), so nothing "
            "of this internal work was queued and no queue was carried in behind it; "
            "there's no requeue verb, and a same-id resend requeues only on proven "
            f"non-arrival, which an attempt-bound filing never has{escape}")
    raise AgentDeliveryError(
        f"internal queue item {item.id} was set aside as "
        f"{document.get('cancel_reason') or 'cancelled'}, which wasn't an operator's "
        "cancel, so nothing of this internal work was queued; restore the standing "
        "copy or remove it, since a cancel answers already cancelled")


def queue_internal_items(
    root: str, target: Target, items: Sequence[InternalQueueItem], *,
    recipient_agent: str | None = None, recipient_token: str | None = None,
    max_artifact_bytes: int | None = None,
) -> list[bool]:
    """Queue agentctl's own items in order, under one delivery lock.

    This bypasses every managed-send gate on purpose, because the
    caller owns the lifecycle lock and the work must land whatever
    the record says. A rerun after a crash must finish what it found,
    but an identifier standing in some phase isn't automatically this
    item done: every standing copy is checked before anything is
    written, and only an exact pending, inflight or processed copy — or
    one an operator cancelled — counts. A write that fails stops the
    rest and names what already
    stands, so a pair never reads as wholly queued or wholly absent
    when it's neither. Answers, per item, whether this call wrote it.
    """
    # Everything deterministic is judged before the first write, so
    # the failures left inside the lock are the I/O ones the message
    # below describes.
    for item in items:
        # Every kind, before the binding or any item writes: an
        # unknown kind on the second item mustn't leave the first
        # standing as half a pair.
        _validated_send_kind(item.send_kind)
        if not item.text:
            raise AgentDeliveryError("message must not be empty")
        if _MESSAGE_ID.fullmatch(item.id) is None:
            raise AgentDeliveryError(
                "message id must be 1-255 ASCII letters, digits, dots, underscores, or "
                "hyphens and must start with a letter or digit")
        if item.delivery_order is not None:
            _delivery_order_document(item.delivery_order, item.id)
    _bind_queue(root, target, max_artifact_bytes=max_artifact_bytes,
                allow_legacy_workspace_binding=True)
    directory_identity = _queue_directory_identity(root)
    lock_path = os.path.join(root, ".delivery.lock")
    descriptor = _open_private_lock(lock_path, "queue delivery lock")
    took = False
    try:
        took = _acquire_flock_bounded(
            descriptor, deadline=None, sleep=time.sleep,
            monotonic=time.monotonic, purpose="queue delivery lock")
        _verify_queue_lock(root, directory_identity, lock_path, descriptor, "queue delivery lock")
        # Every standing copy first, so a bad rerun never leaves half a pair.
        already = [_internal_item_standing(root, item, max_artifact_bytes) for item in items]
        # A processed item beside a stale filing is done, and the
        # filing mustn't hold the queue this work is about to join.
        for item in items:
            _settle_processed_copies(root, item.id, max_artifact_bytes)
        written: list[bool] = []
        standing: list[str] = []
        for item, stands in zip(items, already, strict=True):
            if stands:
                written.append(False)
                standing.append(item.id)
                continue
            # The lock above is the serialization, so the enqueue
            # takes no second one.
            try:
                _enqueue(root, item.text, message_id=item.id, serialize=False,
                         send_kind=item.send_kind,
                         max_artifact_bytes=max_artifact_bytes,
                         recipient_agent=recipient_agent, recipient_token=recipient_token,
                         sender_agent=item.sender_agent,
                         delivery_order=item.delivery_order,
                         no_derived_sender=item.no_derived_sender, internal=True)
            except AgentDeliveryError as error:
                raise AgentDeliveryError(
                    f"queueing {item.id} failed: {error}; "
                    + ("nothing of this internal work was queued" if not standing else
                       f"{', '.join(standing)} already stand(s) in the queue, so a rerun "
                       "finishes the rest rather than queueing anything twice")
                ) from error
            written.append(True)
            standing.append(item.id)
        return written
    finally:
        _release_flock(descriptor, took)
        os.close(descriptor)


def _binding(target: Target) -> dict[str, object]:
    """Identity authority for a queue: stable session when present, otherwise exact pane."""
    identity: dict[str, object]
    if target.session_value is not None:
        identity = {"kind": "session", "agent": target.session_agent, "value": target.session_value}
    else:
        identity = {"kind": "pane", "pane_id": target.pane_id}
    identity.update(
        {
            "expected_agent": target.expected_agent,
            "expected_workspace": target.expected_workspace,
            "expected_cwd": None if target.expected_cwd is None else _real(target.expected_cwd),
        }
    )
    return identity


def _same_binding_identity(left: object, right: object) -> bool:
    """Compare every durable delivery-identity assertion exactly."""
    return isinstance(left, dict) and isinstance(right, dict) and left == right


def _binding_identity_matches(
    actual: object, expected: object, *, allow_legacy_workspace_binding: bool,
) -> bool:
    """Accept an old managed label only for a deliberately unpinned managed target."""
    if _same_binding_identity(actual, expected):
        return True
    if (not allow_legacy_workspace_binding or not isinstance(actual, dict)
            or not isinstance(expected, dict)
            or expected.get("expected_workspace") is not None
            or not isinstance(actual.get("expected_workspace"), str)):
        return False
    compatible = dict(actual)
    compatible["expected_workspace"] = None
    return compatible == expected


def _target_lock_name(pane_id: str) -> str:
    """Return the lock file name for one resolved live pane, independent of its directory."""
    identity: dict[str, object] = {"kind": "pane", "pane_id": pane_id}
    # ``ensure_ascii=False`` pins the command's UTF-8 lock encoding for every resolved pane id.
    encoded = json.dumps(identity, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
    return f"{hashlib.sha256(encoded).hexdigest()}.lock"


def _host_target_lock_root() -> str:
    """Return the directory every agentctl process for this user serializes pane delivery in.

    It is account state, resolved from the account database rather than ``$HOME`` or
    ``$TMPDIR``, so callers with different environments still meet on one file. It must not be
    under ``/tmp`` or ``/var/tmp``: the host's daily cleaner deletes files there by modification
    time, and a lock file is never written, so once the file was four days old the cleaner could
    delete it while it was held and a second sender would lock a fresh file at the same path.
    """
    return _target_lock_root_under(HerdrClient._account_home())


def _target_lock_root_under(home: str) -> str:
    """Return the account-state lock root under ``home``, which must be absolute.

    A relative home would resolve against each caller's working directory, so senders started
    in different directories would lock different files.
    """
    if not os.path.isabs(home):
        raise AgentDeliveryError(f"account home directory is not an absolute path: {home}")
    return os.path.join(home, ".local", "state", "agentctl", "target-locks")


def _legacy_host_target_lock_root() -> str:
    """Return the root earlier editions lock in. New editions lock it second."""
    return os.path.join("/tmp", f"herdr-agent-target-locks-{os.getuid()}")


def _env_target_lock_roots() -> tuple[str, str] | None:
    """Return test-injectable target-lock roots from ``AGENTCTL_TARGET_LOCK_ROOT`` (#1480).

    When the variable names an absolute directory, locks live there and in its
    ``legacy`` child, so tests never touch the real account or ``/tmp`` roots.
    Unset or empty keeps the production roots. A relative value is refused:
    senders started in different directories would lock different files.
    """
    root = os.environ.get("AGENTCTL_TARGET_LOCK_ROOT")
    if not root:
        return None
    if not os.path.isabs(root):
        raise AgentDeliveryError(
            f"AGENTCTL_TARGET_LOCK_ROOT is not an absolute path: {root}"
        )
    return root, os.path.join(root, "legacy")


def _host_target_lock_roots() -> tuple[str, str]:
    """Return the roots every agentctl process on the host locks in, in acquisition order."""
    injected = _env_target_lock_roots()
    if injected is not None:
        return injected
    return _host_target_lock_root(), _legacy_host_target_lock_root()


def _target_lock_paths(name: str) -> tuple[str, str]:
    """Return the lock files for one target name in acquisition order: account state, then legacy."""
    paths = []
    for lock_root, purpose in zip(
        _host_target_lock_roots(),
        ("host-wide target lock directory", "legacy host-wide target lock directory"),
    ):
        os.makedirs(lock_root, mode=0o700, exist_ok=True)
        _validate_private_directory(lock_root, purpose)
        paths.append(os.path.join(lock_root, _target_lock_name(name)))
    return paths[0], paths[1]


class _TargetLock:
    """One held host-wide target lock; closing it releases every file it holds.

    It holds the file under the account-state root and, while editions that know only the
    legacy ``/tmp`` root may still run, the legacy file as well, so a new and an old process
    still exclude each other. Every new process takes both in that fixed order and an old
    process takes only the legacy file, so the two orders cannot deadlock.
    """

    def __init__(self, descriptors: Sequence[int]) -> None:
        self._descriptors = list(descriptors)

    def close(self) -> None:
        while self._descriptors:
            descriptor = self._descriptors.pop()
            # Explicitly, as the Rust edition's HeldLock drops: a lock
            # released by close alone stays held while a child forked
            # under it sits between fork and exec.
            try:
                fcntl.flock(descriptor, fcntl.LOCK_UN)
            except OSError:
                pass
            os.close(descriptor)

    def __enter__(self) -> "_TargetLock":
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()


def _flock_exclusive(descriptor: int, _path: str) -> None:
    fcntl.flock(descriptor, fcntl.LOCK_EX)


# Locks this thread holds, by (thread, device, inode) of the lock file, with
# how many holders each has (#1723, as in the Rust edition): flock belongs to
# the open file description, so a second flock on a file this thread already
# holds — through a fresh descriptor, as a lifecycle path holding a queue's
# locks and calling back into queue code does — waits on the thread itself
# for ever. Another thread's hold still contends normally.
_HELD_FLOCKS: dict[tuple[int, int, int], int] = {}
_HELD_FLOCKS_GUARD = threading.Lock()


def _acquire_flock(descriptor: int) -> bool:
    """Flock `descriptor`, or count one more hold when this process already
    holds that file. True when this call took the flock (and must release it).

    The registry guard is never held across the flock: a wait for a contended
    lock can re-enter queue code (a test's flock hook does exactly that), and
    a guard held across it would wait on this same thread (#1723's shard hang).
    """
    key = _flock_key(descriptor)
    with _HELD_FLOCKS_GUARD:
        if key in _HELD_FLOCKS:
            _HELD_FLOCKS[key] += 1
            return False
    fcntl.flock(descriptor, fcntl.LOCK_EX)
    with _HELD_FLOCKS_GUARD:
        _HELD_FLOCKS[key] = _HELD_FLOCKS.get(key, 0) + 1
    return True


def _lock_deadline_error(purpose: str) -> AgentDeliveryError:
    return AgentDeliveryError(
        f"send gave up at its deadline waiting to lock {purpose}; "
        "the queued item (if any) is intact and was not duplicated: "
        "check it with `agentctl status` for this agent, or retire "
        "it with `agentctl queue retire` / `agentctl cancel`"
    )


def _acquire_flock_bounded(descriptor: int, *, deadline: float | None,
                           sleep: Callable[[float], None],
                           monotonic: Callable[[], float],
                           purpose: str) -> bool:
    """As :func:`_acquire_flock`, but give up at `deadline` (a monotonic
    time) instead of blocking in the kernel indefinitely (#2036
    agentctl-send-timeout-inotify-wait). The attempt comes before the
    deadline check, so a free lock is still taken past the deadline;
    only a held one ends the wait.

    With no deadline there is nothing to give up at, so the wait is the
    kernel's blocking flock, which wakes the moment the holder releases:
    no polling, and a hook on the blocking call sees it as before."""
    if deadline is None:
        return _acquire_flock(descriptor)
    key = _flock_key(descriptor)
    with _HELD_FLOCKS_GUARD:
        if key in _HELD_FLOCKS:
            _HELD_FLOCKS[key] += 1
            return False
    while True:
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            break
        except BlockingIOError:
            if monotonic() >= deadline:
                raise _lock_deadline_error(purpose) from None
            sleep(0.01)
    with _HELD_FLOCKS_GUARD:
        _HELD_FLOCKS[key] = _HELD_FLOCKS.get(key, 0) + 1
    return True


def _try_acquire_flock(descriptor: int) -> bool | None:
    """As :func:`_acquire_flock`, without waiting: which hold this call
    took, or ``None`` when another holder has the file (#2640).  A try
    is not a wait, so it adds no edge to the lock order; a caller that
    finds the lock held must release every later lock before it waits.
    """
    key = _flock_key(descriptor)
    with _HELD_FLOCKS_GUARD:
        if key in _HELD_FLOCKS:
            _HELD_FLOCKS[key] += 1
            return False
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return None
    with _HELD_FLOCKS_GUARD:
        _HELD_FLOCKS[key] = _HELD_FLOCKS.get(key, 0) + 1
    return True


def _release_flock(descriptor: int, took: bool) -> None:
    """Release one hold counted by :func:`_acquire_flock`; only the holder that
    took the flock unlocks it, so a nested hold's release changes nothing."""
    key = _flock_key(descriptor)
    unlock = False
    with _HELD_FLOCKS_GUARD:
        depth = _HELD_FLOCKS.get(key, 0)
        if depth <= 1:
            _HELD_FLOCKS.pop(key, None)
            unlock = took
        else:
            _HELD_FLOCKS[key] = depth - 1
    if unlock:
        fcntl.flock(descriptor, fcntl.LOCK_UN)


def _flock_key(descriptor: int) -> tuple[int, int, int]:
    held = os.fstat(descriptor)
    return threading.get_ident(), held.st_dev, held.st_ino


# Longest an ordinary waiter defers to a registered urgent or watcher
# waiter without a break before it tries the locks anyway (#2834
# agentctl-delivery-lag, the Rust edition's PRIORITY_DEFERENCE).
_PRIORITY_DEFERENCE_SECONDS = 300.0


def _unlock_flocks(descriptors: Sequence[int]) -> None:
    for descriptor in descriptors:
        try:
            fcntl.flock(descriptor, fcntl.LOCK_UN)
        except OSError:
            pass


def _hold_ordinary_gates(locks: Sequence[tuple[int, int, int]]) -> list[int] | None:
    """Hold every urgent gate, then every watcher gate, exclusive, each
    rank's gates in the set's order; ``None`` when one is held, with any
    gate taken first let go again (#2834)."""
    held: list[int] = []
    try:
        for gate in ([urgent for _lock, urgent, _watcher in locks]
                     + [watcher for _lock, _urgent, watcher in locks]):
            # Named before the flock, so an interruption between taking
            # it and recording it still lets the cleanup below unlock it
            # (unlocking a gate this descriptor does not hold is a no-op).
            held.append(gate)
            fcntl.flock(gate, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        _unlock_flocks(held)
        return None
    except BaseException:
        _unlock_flocks(held)
        raise
    return held


def _try_ordinary_locks(locks: Sequence[tuple[int, int, int]],
                        keys: Sequence[tuple[int, int, int]],
                        already_held: Sequence[bool], *, counted: bool) -> list[bool] | None:
    """Try every lock exclusive in the set's order, without waiting: which
    locks this call took, or ``None`` when one is held, with any lock taken
    first let go again, so no attempt holds one lock while it waits or
    defers on another (#2834)."""
    taken: list[int] = []
    taken_keys: set[tuple[int, int, int]] = set()
    took: list[bool] = []
    try:
        for (descriptor, _urgent, _watcher), key, already in zip(locks, keys, already_held):
            if already or (counted and key in taken_keys):
                # This thread already holds the file (or has just taken
                # the same inode under another name of the set): one more
                # counted hold, never a flock against itself (#1723).
                took.append(False)
                continue
            taken.append(descriptor)
            taken_keys.add(key)
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            took.append(True)
    except BlockingIOError:
        _unlock_flocks(taken)
        return None
    except BaseException:
        _unlock_flocks(taken)
        raise
    return took


def _acquire_ordinary_flocks(locks: Sequence[tuple[int, int, int]], *, counted: bool,
                             deadline: float | None = None,
                             deference: float = _PRIORITY_DEFERENCE_SECONDS,
                             sleep: Callable[[float], None] = time.sleep,
                             monotonic: Callable[[], float] = time.monotonic) -> list[bool] | None:
    """Take every lock of `locks` -- ``(lock, urgent gate, watcher gate)``
    descriptors -- in one ordinary-rank acquisition (#2834
    agentctl-delivery-lag): which locks this call took, or ``None`` when
    `deadline` (a monotonic time) passed with a lock or a gate still held.

    This is the ordinary rank of the Rust edition's ranked acquisition;
    Python has no urgent or watcher sender, so it never registers on a
    gate of its own. An attempt before the cap below holds every urgent
    gate and then every watcher gate exclusive across its non-blocking
    attempts on the locks, so no registered urgent or watcher waiter on a
    lock in the set exists at the instant of an attempt on it; a failed
    attempt releases the gates and any lock it took before sleeping 10 ms,
    so nobody holds one
    lock while waiting or deferring on another, and the gates are let go
    as soon as the locks are held. A waiter that has deferred for
    `deference` seconds without a break -- the cap resets on any poll
    that obtains every gate, even one whose lock was then busy, and is
    sticky across later gate refusals until such a poll -- tries the
    locks with no gates held anyway, so a stopped gate holder cannot hold
    ordinary work off free locks for ever. No first-in-first-out order is
    promised inside the rank. The attempt comes first and the deadline
    check after it, the sleep untruncated, so a deadline already past is
    exactly one attempt and an attempt just after the deadline can still
    succeed.

    With `counted`, the holds are this thread's counted, reentrant holds
    (#1723), counted only on success and all at once. A set whose every
    lock this thread already holds skips the gates entirely: checking
    them would defer to the very ranked waiter waiting for this holder,
    and the guarantee binds new waiters, not holders. A set only some of
    whose locks are already held checks the whole gate set and skips
    flocking the held locks, so it can stall to the cap but never on
    itself. Gates never enter the counted holds, and another thread
    still contends normally. Without `counted` nothing is registered and
    nothing is reentrant, as layout migration needs: a thread already
    holding a lock of the set finds it busy. An error other than a held
    gate or lock releases any partial gates and locks and propagates,
    with no hold counted."""
    if not locks:
        return []
    keys = [_flock_key(descriptor) for descriptor, _urgent, _watcher in locks]
    deferring_since: float | None = None
    while True:
        if counted:
            with _HELD_FLOCKS_GUARD:
                already_held = [key in _HELD_FLOCKS for key in keys]
        else:
            already_held = [False] * len(locks)
        if counted and all(already_held):
            took = [False] * len(locks)
        else:
            gates = _hold_ordinary_gates(locks)
            if gates is not None:
                deferring_since = None
                turn = True
            else:
                gates = []
                now = monotonic()
                if deferring_since is None:
                    deferring_since = now
                turn = now - deferring_since >= deference
            if not turn:
                took = None
            else:
                try:
                    took = _try_ordinary_locks(locks, keys, already_held, counted=counted)
                finally:
                    _unlock_flocks(gates)
            if took is None:
                if deadline is not None and monotonic() >= deadline:
                    return None
                sleep(0.01)
                continue
        if counted:
            with _HELD_FLOCKS_GUARD:
                for key in keys:
                    _HELD_FLOCKS[key] = _HELD_FLOCKS.get(key, 0) + 1
        return took


def _lock_target(
    name: str, purpose: str, wait: Callable[[int, str], None] = _flock_exclusive
) -> _TargetLock:
    """Open and lock every file of one target lock in order, waiting on each with ``wait``."""
    lock = _TargetLock(())
    try:
        paths = _target_lock_paths(name)
        for path in paths:
            _lock_current_file(path, purpose, lock._descriptors, wait)
        _refresh_lock_files_when_due(
            os.path.join(os.path.dirname(paths[0]), _LEGACY_REFRESH_MARKER),
            os.path.dirname(paths[1]),
        )
    except BaseException:
        lock.close()
        raise
    return lock


def _lock_target_within(name: str, purpose: str, seconds: float) -> _TargetLock:
    """Lock one target like ``_lock_target``, giving up after ``seconds`` instead of waiting.

    Used where the caller already holds another target lock, so it can never deadlock.
    """
    deadline = time.monotonic() + seconds

    def wait(descriptor: int, _path: str) -> None:
        while True:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    raise AgentDeliveryError(
                        f"{purpose} for {name} is held by another sender"
                    ) from None
                time.sleep(0.05)

    return _lock_target(name, purpose, wait)


def _lock_target_bounded(
    name: str, purpose: str, *, deadline: float | None,
    sleep: Callable[[float], None], monotonic: Callable[[], float],
) -> _TargetLock:
    """Lock one target like ``_lock_target``, giving up at `deadline`.

    With no deadline the wait is the kernel's blocking flock, as in
    :func:`_acquire_flock_bounded`. A held pane lock ends a drain's
    pre-typing wait at its deadline, the first lock no more than a
    retake after a yield while holding queue delivery (#2640), while
    a free one is taken past it, since the attempt comes first.
    """
    if deadline is None:
        return _lock_target(name, purpose)

    def wait(descriptor: int, _path: str) -> None:
        while True:
            try:
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return
            except BlockingIOError:
                if monotonic() >= deadline:
                    raise _lock_deadline_error(purpose) from None
                sleep(0.01)

    return _lock_target(name, purpose, wait)


def _lock_current_file(
    path: str,
    purpose: str,
    held: list[int],
    wait: Callable[[int, str], None] = _flock_exclusive,
) -> None:
    """Lock the file at ``path``, retrying until it is still the file the path names.

    The descriptor is appended to ``held`` as soon as it is opened, before it is locked, so the
    caller owns it, and releases it on any failure, from the moment it can hold a lock.

    The host's daily cleaner deletes ``/tmp`` files by modification time, so it can unlink a
    lock file while a sender waits on it. A sender that then took the lock would hold a file no
    other process can open, while the next sender locked a fresh file at the same path; the
    check after locking sends it back to contend on the file that is there. The file's
    modification time is then set to now.
    """
    while True:
        held.append(_open_private_lock(path, purpose))
        descriptor = held[-1]
        wait(descriptor, path)
        locked = os.fstat(descriptor)
        try:
            current = os.stat(path, follow_symlinks=False)
        except FileNotFoundError:
            current = None
        if current is not None and (current.st_dev, current.st_ino) == (
            locked.st_dev,
            locked.st_ino,
        ):
            os.utime(descriptor)
            return
        os.close(held.pop())


# The account-state file whose modification time records the last refresh of the /tmp lock
# files. It lives outside /tmp, so the cleaner never removes it.
_LEGACY_REFRESH_MARKER = "legacy-locks-refreshed"
# How often senders refresh the /tmp lock files: far inside the cleaner's four days, and rare
# enough that a steady stream of deliveries does not scan a directory each time.
_LEGACY_REFRESH_SECONDS = 60 * 60


def _refresh_lock_files_when_due(marker: str, directory: str) -> None:
    """Refresh every lock file in ``directory`` unless ``marker`` shows a refresh within the
    last ``_LEGACY_REFRESH_SECONDS``. A missing marker, or one dated in the future, is due."""
    now = time.time()
    try:
        age: float | None = now - os.stat(marker).st_mtime
    except OSError:
        age = None
    if age is not None and 0 <= age < _LEGACY_REFRESH_SECONDS:
        return
    # A marker that cannot be written only means the next sender refreshes again.
    try:
        descriptor = os.open(marker, os.O_WRONLY | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
        try:
            os.utime(descriptor, (now, now))
        finally:
            os.close(descriptor)
    except OSError:
        pass
    _refresh_lock_files(directory)


def _refresh_lock_files(directory: str) -> None:
    """Set the modification time of every lock file in ``directory`` to now.

    Refreshing only the file a sender locks leaves two gaps. The cleaner examines a file and
    deletes it a moment later, so a file that was four days old when examined can be deleted
    just after a sender refreshed and locked it. And a target no one sends to for four days
    ages out while a process that takes only the ``/tmp`` file may still open it. Refreshing
    the whole directory at least hourly means no file there reaches four days while any
    process that takes both files delivers on the host. Failures are ignored: a file that another
    sender is creating or the cleaner is deleting needs nothing from this sender, whose own
    lock is already valid.
    """
    try:
        entries = list(os.scandir(directory))
    except OSError:
        return
    for entry in entries:
        if entry.name.endswith(".lock"):
            try:
                os.utime(entry.path, follow_symlinks=False)
            except OSError:
                pass


def _lock_resolved_target(
    client: HerdrClient, target: Target, *, deadline: float | None = None,
    sleep: Callable[[float], None] = time.sleep,
    monotonic: Callable[[], float] = time.monotonic,
) -> tuple[_TargetLock, str, AgentPaneInfo]:
    """Lock the initially resolved pane and prove the target did not move while waiting.

    With `deadline` (a monotonic time) the pane wait gives up by then,
    as a drain's first pane lock must (#2640); without one it is the
    kernel's blocking flock, as the other callers have always had."""

    initial = resolve_target(client, target)
    lock = _lock_target_bounded(
        initial.pane_id, "host-wide target lock", deadline=deadline,
        sleep=sleep, monotonic=monotonic,
    )
    keep_open = False
    try:
        confirmed = resolve_target(client, target)
        if confirmed.pane_id != initial.pane_id:
            raise AgentDeliveryError(
                f"target moved from pane {initial.pane_id!r} to {confirmed.pane_id!r} "
                "while waiting for its host-wide lock"
            )
        keep_open = True
        return lock, initial.pane_id, confirmed
    finally:
        if not keep_open:
            lock.close()


def _bind_queue(
    root: str, target: Target, *, max_artifact_bytes: int | None = None,
    allow_legacy_workspace_binding: bool = False,
) -> tuple[int, int]:
    """Create or verify the durable queue-to-target binding under its own lock."""
    if not (target.pane_id or target.session_value):
        raise AgentDeliveryError("target needs --pane or a stable session value")
    max_artifact_bytes = _effective_artifact_limit(max_artifact_bytes)
    _prepare(root)
    directory_identity = _queue_directory_identity(root)
    lock_path = os.path.join(root, ".binding.lock")
    binding_path = os.path.join(root, "target.json")
    descriptor = _open_private_lock(lock_path, "queue binding lock")
    expected = _binding(target)
    took_binding = False
    try:
        took_binding = _acquire_flock(descriptor)
        _verify_queue_lock(root, directory_identity, lock_path, descriptor, "queue binding lock")
        policy = _ACTIVE_ATOMIC_POLICY.get()
        if policy is not None:
            # Bootstrap binding is read before the delivery lock/recovery
            # phase. Finish any interrupted publication under binding ->
            # atomic before deciding whether to create or read target.json.
            with atomic_write_recovery(policy):
                pass
        if os.path.lexists(binding_path):
            actual = _read_queue_json(
                binding_path, "queue target binding", require_private=True,
                max_artifact_bytes=max_artifact_bytes,
            )
            if not _binding_identity_matches(
                actual, expected,
                allow_legacy_workspace_binding=allow_legacy_workspace_binding,
            ):
                raise AgentDeliveryError(
                    _bounded_error(
                        f"queue {root} is bound to {actual!r}, refusing different target {expected!r}",
                        max_artifact_bytes,
                    )
                )
        else:
            _atomic_json(binding_path, expected, max_artifact_bytes=max_artifact_bytes)
    finally:
        _release_flock(descriptor, took_binding)
        os.close(descriptor)
    return directory_identity


def rebind_queue(root: str, previous: Target, replacement: Target) -> None:
    """Replace an exact queue binding while excluding concurrent delivery.

    Accepting an already-installed replacement makes recovery idempotent when
    the binding commit succeeded but the surrounding agent-record commit did
    not.
    """
    for target in (previous, replacement):
        if not (target.pane_id or target.session_value):
            raise AgentDeliveryError("target needs --pane or a stable session value")
    _prepare(root)
    directory_identity = _queue_directory_identity(root)
    delivery_path = os.path.join(root, ".delivery.lock")
    binding_lock_path = os.path.join(root, ".binding.lock")
    binding_path = os.path.join(root, "target.json")
    delivery_descriptor = _open_private_lock(delivery_path, "queue delivery lock")
    binding_descriptor = -1
    took_delivery = took_binding = False
    try:
        took_delivery = _acquire_flock(delivery_descriptor)
        _verify_queue_lock(root, directory_identity, delivery_path, delivery_descriptor, "queue delivery lock")
        binding_descriptor = _open_private_lock(
            binding_lock_path, "queue binding lock"
        )
        took_binding = _acquire_flock(binding_descriptor)
        _verify_queue_lock(root, directory_identity, binding_lock_path, binding_descriptor, "queue binding lock")
        old = _binding(previous)
        new = _binding(replacement)
        if os.path.lexists(binding_path):
            actual = _read_queue_json(
                binding_path, "queue target binding", require_private=True,
            )
            if (not _same_binding_identity(actual, old)
                    and not _same_binding_identity(actual, new)):
                raise AgentDeliveryError(
                    f"queue {root} is bound to {actual!r}, refusing move "
                    f"from {old!r} to {new!r}"
                )
            if actual != new:
                _atomic_json(binding_path, new)
        else:
            _atomic_json(binding_path, new)
    finally:
        if binding_descriptor >= 0:
            _release_flock(binding_descriptor, took_binding)
            os.close(binding_descriptor)
        _release_flock(delivery_descriptor, took_delivery)
        os.close(delivery_descriptor)


def rebind_queue_after(
    root: str,
    previous: Target,
    operation: Callable[[], tuple[Target, object]],
    *, already_replacement: Target | None = None,
    allow_legacy_workspace_binding: bool = False,
) -> object:
    """Run an irreversible move only after proving its queue can be rebound.

    The queue delivery and binding locks remain held across ``operation``.  This
    gives move the same delivery-lock-before-target-lock order as drain and
    prevents a foreign binding from being discovered after Herdr changed state.
    """
    if not (previous.pane_id or previous.session_value):
        raise AgentDeliveryError("target needs --pane or a stable session value")
    _prepare(root)
    directory_identity = _queue_directory_identity(root)
    delivery_path = os.path.join(root, ".delivery.lock")
    binding_lock_path = os.path.join(root, ".binding.lock")
    binding_path = os.path.join(root, "target.json")
    delivery_descriptor = _open_private_lock(delivery_path, "queue delivery lock")
    binding_descriptor = -1
    took_delivery = took_binding = False
    try:
        took_delivery = _acquire_flock(delivery_descriptor)
        _verify_queue_lock(root, directory_identity, delivery_path, delivery_descriptor, "queue delivery lock")
        binding_descriptor = _open_private_lock(binding_lock_path, "queue binding lock")
        took_binding = _acquire_flock(binding_descriptor)
        _verify_queue_lock(root, directory_identity, binding_lock_path, binding_descriptor, "queue binding lock")
        old = _binding(previous)
        if os.path.lexists(binding_path):
            actual = _read_queue_json(
                binding_path, "queue target binding", require_private=True,
            )
            replacement_allowed = (
                already_replacement is not None
                and _same_binding_identity(actual, _binding(already_replacement))
            )
            if (not _binding_identity_matches(
                    actual, old,
                    allow_legacy_workspace_binding=allow_legacy_workspace_binding,
                ) and not replacement_allowed):
                raise AgentDeliveryError(
                    f"queue {root} is bound to {actual!r}, refusing move from {old!r}"
                )
        replacement, result = operation()
        if not (replacement.pane_id or replacement.session_value):
            raise AgentDeliveryError("target needs --pane or a stable session value")
        new = _binding(replacement)
        _atomic_json(binding_path, new)
        return result
    finally:
        if binding_descriptor >= 0:
            _release_flock(binding_descriptor, took_binding)
            os.close(binding_descriptor)
        _release_flock(delivery_descriptor, took_delivery)
        os.close(delivery_descriptor)


def pending_prompts(root: str) -> list[tuple[str, int | None]]:
    """The inbox's prompts with their enqueue time in Unix milliseconds when recorded, oldest first."""
    inbox = os.path.join(root, "inbox")
    if not os.path.lexists(inbox):
        return []
    _validate_private_directory(inbox, "queue state directory")
    prompts: list[tuple[str, int | None]] = []
    for name in sorted(name for name in os.listdir(inbox) if name.endswith(".json")):
        queued_at: int | None = None
        try:
            document = _read_queue_json(os.path.join(inbox, name), "queued prompt", require_private=True)
            value = document.get("queued_at") if isinstance(document, dict) else None
            if isinstance(value, (int, float)) and not isinstance(value, bool):
                queued_at = int(value * 1000)
        except (AgentDeliveryError, OSError):
            queued_at = None
        prompts.append((name[:-5], queued_at))
    return prompts


def queue_binding_mismatch(
    root: str, target: Target,
) -> tuple[dict[str, object], dict[str, object]] | None:
    """The queue's binding and the one ``target`` needs when they disagree, else None (#1020)."""
    binding_path = os.path.join(root, "target.json")
    if not os.path.lexists(binding_path):
        return None
    actual = _read_queue_json(binding_path, "queue target binding", require_private=True)
    expected = _binding(target)
    if isinstance(actual, dict) and _binding_identity_matches(
            actual, expected, allow_legacy_workspace_binding=True):
        return None
    return (actual if isinstance(actual, dict) else {"binding": actual}), expected


def _validate_existing_binding(
    root: str, target: Target, *, allow_legacy_workspace_binding: bool = False,
) -> None:
    """Read-only binding validation for observational commands such as status."""

    if not os.path.lexists(root):
        return
    _validate_private_directory(root, "queue directory")
    binding_path = os.path.join(root, "target.json")
    if not os.path.lexists(binding_path):
        return
    expected = _binding(target)
    actual = _read_queue_json(binding_path, "queue target binding", require_private=True)
    if not _binding_identity_matches(
        actual, expected,
        allow_legacy_workspace_binding=allow_legacy_workspace_binding,
    ):
        raise AgentDeliveryError(
            f"queue {root} is bound to {actual!r}, refusing different target {expected!r}"
        )


#: Queue directories only the Rust edition understands: a second inbox whose prompts may expire
#: or be a proved bare slash command (#2838), tombstones, and prompts set aside untyped.
QUEUE_LANES = ("inbox.v2", "cancel", "cancelled")


def _tombstone_state(root: str, basename: str) -> str:
    """What work one tombstone still has in ``root``, mirroring the queue crate.

    The order is the safety argument. A live copy in either inbox
    or ``inflight/`` is what the tombstone stops, so it outranks
    everything; a readable barrier filing in ``failed/`` or a dated
    archive comes next, since the tombstone may be the operator's
    only release record and a cancelled copy beside the filing
    doesn't change that. Only settled copies mean the tombstone is
    spent — nothing there can type, and no gate ranks a filing it
    can't read — while an identifier no directory holds yet is
    still waiting, because an item that arrives later is set aside
    by it too. No artifact bound applies here, since whether a
    tombstone has work left shouldn't change with the bound one
    caller happened to bring.
    """
    def present(directory: str) -> bool:
        return os.path.lexists(os.path.join(directory, basename))

    if any(present(os.path.join(root, lane))
           for lane in ("inbox", "inbox.v2", "inflight")):
        return "live"
    failed = _failed_directories(root)
    for directory in failed:
        try:
            document = _load(os.path.join(directory, basename))
        except (AgentDeliveryError, OSError):
            continue
        if _barrier_rank(document, basename[:-5]) is not None:
            return "failed_barrier"
    if (present(os.path.join(root, "processed"))
            or present(os.path.join(root, "cancelled"))
            or any(present(directory) for directory in failed)):
        return "spent"
    return "unknown"


def _consume_spent_tombstone(root: str, basename: str) -> bool:
    """Remove one tombstone, but only once nothing still needs it.

    A path that just settled one copy can't tell that from the copy
    alone: a live duplicate in another lane, or a barrier filing
    whose release hasn't settled, keeps the tombstone waiting. The
    caller holds the delivery lock.
    """
    if _tombstone_state(root, basename) != "spent":
        return False
    tombstone = os.path.join(root, "cancel", basename)
    try:
        os.unlink(tombstone)
    except OSError:
        return False
    _fsync_dir(os.path.dirname(tombstone))
    return True


def _sweep_spent_tombstones(root: str) -> list[str]:
    """Remove the tombstones with no work left in ``root``.

    An older revive copied tombstones beside the cancelled and
    failed copies it had just made, and expiry or a supersede could
    leave the same shape, with no drain holding an item to clear
    any of them with. The caller holds the delivery lock; a cancel
    that couldn't take that lock can still write a tombstone while
    this runs, but the sweep only removes one whose settled copy
    already stands, and that copy blocks every same-id enqueue
    from recreating the live item afterward.
    """
    try:
        names = sorted(os.listdir(os.path.join(root, "cancel")))
    except OSError:
        return []
    return [name[:-5] for name in names if name.endswith(".json")
            and _consume_spent_tombstone(root, name)]


def queue_lane_refusal(root: str) -> str | None:
    """Why this package must not drain, deliver, or enqueue in ``root``, or None.

    A queue with prompts in ``inbox.v2/`` (where a proved
    ``raw_slash`` command, #2838), a waiting tombstone in ``cancel/``, or an inbox prompt
    that carries a future ``not_after`` or ``raw_slash`` holds prompts this package
    would type without honouring their expiry, tombstone or sender proof. A passed
    or invalid ``not_after`` in ``inbox/`` blocks nothing at selection: the drain judges
    that prompt in this order once the claim judgement leaves it clear -- expiry where
    that pass reaches a clean copy, else the count parse and then the reading at its
    turn, which isn't quite the answer a deadline landing during a wait gets -- and a
    null one is no deadline at all. Writers
    still put a real deadline in ``inbox.v2/``, so the future value this refuses is
    a hand edit, and typing it here would promise a deadline across a wait this
    package never selected it for. Prompts already set aside
    in ``cancelled/`` need nothing from this package, so they alone do not block it;
    ``_enqueue`` still refuses their identifiers. A spent tombstone doesn't
    block it either, since only settled copies stand beside one and the
    next drain removes it under the delivery lock. This check stays
    read-only, because an unserialized enqueue shouldn't wait behind a
    drain to learn that a tombstone has no work left.
    """
    for lane in ("inbox.v2", "cancel"):
        try:
            waiting = [name for name in os.listdir(os.path.join(root, lane)) if name.endswith(".json")]
        except FileNotFoundError:
            continue
        except OSError as error:
            return f"queue {root} has a {lane}/ this edition cannot read ({error})"
        if lane == "cancel":
            waiting = [name for name in waiting
                       if _tombstone_state(root, name) != "spent"]
        if waiting:
            return f"queue {root} has {len(waiting)} item(s) in {lane}/"
    inbox = os.path.join(root, "inbox")
    try:
        names = sorted(os.listdir(inbox))
    except OSError:
        return None
    for name in names:
        if not name.endswith(".json"):
            continue
        path = os.path.join(inbox, name)
        try:
            # Only a regular file is read: a FIFO or device planted under a .json name would
            # block or misbehave, and the drain quarantines such entries itself.
            if not stat.S_ISREG(os.lstat(path).st_mode):
                continue
            descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
            with os.fdopen(descriptor, encoding="utf-8") as handle:
                document = json.load(handle)
            _validate_json_depth(document, finite=False)
        except (OSError, ValueError, RecursionError):
            continue
        if isinstance(document, dict):
            if "raw_slash" in document:
                return f"queue {root} holds {name}, which carries raw_slash"
            not_after = document.get("not_after")
            if type(not_after) is int and 0 < not_after <= _U64_MAX:
                try:
                    future = _now_millis() < not_after
                except OSError:
                    # A deadline this drain can't judge refuses the
                    # queue, rather than a sentinel deciding it either
                    # way.
                    future = True
                if future:
                    return f"queue {root} holds {name}, which carries not_after"
    return None


def _refuse_queue_lanes(root: str) -> None:
    reason = queue_lane_refusal(root)
    if reason is not None:
        raise AgentDeliveryError(
            f"{reason}: prompts there may expire, be cancelled, or be a proved bare slash "
            "command, which only the Rust edition of "
            "agentctl honours; drain and send with the Rust agentctl (for example DAGRUN_ENGINE=rust)"
        )


def _validate_existing_queue(root: str) -> None:
    """Validate every existing queue directory without creating or tightening it.

    The lanes count beside the four phases, as the Rust queue's
    ``validate_existing_queue`` has them: a file standing where
    ``inbox.v2/``, ``cancel/`` or ``cancelled/`` belongs is damage
    in this queue, not another queue's business. Only a proved
    absence is absent, too. ``lexists`` answers false for a lane a
    sealed root won't let this process look at, which is exactly
    the damage a caller asking "what's pending" must not read as
    an empty queue.
    """

    def stands(path: str, purpose: str) -> bool:
        try:
            os.lstat(path)
        except FileNotFoundError:
            return False
        except OSError as exc:
            raise AgentDeliveryError(
                f"cannot inspect {purpose} {display_path(path)}: "
                f"{_os_error_text(exc)}") from exc
        return True

    if not stands(root, "queue directory"):
        return
    _validate_private_directory(root, "queue directory")
    lanes = tuple(os.path.join(root, name)
                  for name in ("inbox.v2", "cancel", "cancelled"))
    for path in (*_dirs(root), *lanes):
        if stands(path, "queue state directory"):
            _validate_private_directory(path, "queue state directory")


def _pending_identifiers(root: str) -> list[str]:
    """What's waiting in ``inbox/`` and ``inbox.v2/``, sorted and deduplicated.

    The Rust queue's ``pending_identifiers``, whole: a genuinely
    absent queue answers empty, and every other queue is validated
    entire before either inbox lists anything. That order matters
    more than it looks. A lane replaced by a file, or sealed at
    mode 0, used to glob as no prompts at all, so a paused revive
    reported a clean empty drain over damage once its journal had
    already gone -- and the journal's the only other record there
    was. Non-UTF-8 names aren't message names in either edition.
    """

    try:
        os.lstat(root)
    except FileNotFoundError:
        return []
    except OSError as exc:
        raise AgentDeliveryError(
            f"cannot inspect queue directory {display_path(root)}: "
            f"{_os_error_text(exc)}") from exc
    _validate_existing_queue(root)
    identifiers: set[str] = set()
    for lane in ("inbox", "inbox.v2"):
        path = os.path.join(root, lane)
        try:
            os.lstat(path)
        except FileNotFoundError:
            continue
        except OSError as exc:
            raise AgentDeliveryError(
                f"cannot inspect queue state directory {display_path(path)}: "
                f"{_os_error_text(exc)}") from exc
        try:
            names = os.listdir(path)
        except OSError as exc:
            raise AgentDeliveryError(
                f"cannot list durable queue directory {display_path(path)}: "
                f"{_os_error_text(exc)}") from exc
        for name in names:
            if not name.endswith(".json"):
                continue
            try:
                name.encode("utf-8")
            except UnicodeEncodeError:
                continue
            identifiers.add(name[:-5])
    return sorted(identifiers)


def _check_artifact_size(path: str, max_artifact_bytes: int | None) -> None:
    if max_artifact_bytes is not None and os.stat(path, follow_symlinks=False).st_size > max_artifact_bytes:
        raise _ArtifactTooLarge(f"queue artifact exceeds max_artifact_bytes={max_artifact_bytes}: {display_path(path)}")


def _transition(source: str, destination: str, *, max_artifact_bytes: int | None = None) -> None:
    """Durably rename an artifact and sync both directory entries."""
    source_parent = os.path.dirname(source)
    destination_parent = os.path.dirname(destination)
    _check_artifact_size(source, max_artifact_bytes)
    if os.path.lexists(destination):
        raise AgentDeliveryError(f"refusing to replace durable queue artifact {destination}")
    os.replace(source, destination)
    _fsync_dir(destination_parent)
    if source_parent != destination_parent:
        _fsync_dir(source_parent)


def _retired(root: str, basename: str) -> bool:
    """Whether queue item `basename` is retired: a tombstone in ``cancel/``
    or a copy already in ``cancelled/`` (a hand retirement writes no
    tombstone: #2022 agentctl-cancel-resurrection)."""
    return (os.path.lexists(os.path.join(root, "cancel", basename))
            or os.path.lexists(os.path.join(root, "cancelled", basename)))


def _now_millis() -> int:
    """The current time in Unix milliseconds, the unit of ``not_after``.

    A failure propagates, because only a valid deadline asks for the
    time and no number stands in for one the drain can't judge: the
    epoch would type work whose deadline had passed, and the far
    future would cancel work that may still be live.
    """
    return max(0, time.time_ns() // 1_000_000)


def _set_aside_reason(root: str, basename: str, document: dict[str, object],
                      now_millis: int | None = None) -> tuple[str, str] | None:
    """Why `basename` must not type now, or None.

    The queue crate's ``set_aside_reason`` in its order: a copy already
    in ``cancelled/`` outranks a tombstone, which keeps its own reason
    where it can be read and says nothing where it can't, and both
    outrank the item's ``not_after``. A null deadline is no deadline,
    equality has passed, and a readable value that isn't whole
    unsigned milliseconds reads as invalid here, because typing on a
    guessed reading of a damaged bound is the one answer its writer
    didn't allow; a document the reader won't read at all never
    reaches this reading. What a caller does with the answer is the
    caller's, and the sites don't all ask in the same place: expiry
    and the turn ask before the delivery-order gate, the reload runs
    that gate before a deadline alone, and a count that isn't a count
    quarantines a prompt at its turn before either words can settle
    it. Selection still refuses the queue whole for ``inbox.v2/``, a
    waiting tombstone, an ``inbox/`` ``raw_slash`` and a valid future
    hand edit.
    """
    if os.path.lexists(os.path.join(root, "cancelled", basename)):
        return "cancelled", "already retired"
    tombstone = os.path.join(root, "cancel", basename)
    if os.path.lexists(tombstone):
        try:
            found = _read_queue_json(tombstone, "queue tombstone", require_private=False)
        except (AgentDeliveryError, OSError):
            found = None
        reason = found.get("reason") if isinstance(found, dict) else None
        return "cancelled", reason if isinstance(reason, str) else ""
    not_after = document.get("not_after")
    if not_after is None:
        return None
    if type(not_after) is int and 0 <= not_after <= _U64_MAX:
        # Only a valid deadline needs the clock, so a prompt without
        # one isn't stopped by a clock that won't answer, while a
        # deadline the drain can't judge stops it instead of typing
        # or cancelling on a guess.
        if now_millis is None:
            now_millis = _now_millis()
        if not_after > now_millis:
            return None
        return "expired", f"not_after {not_after} passed at {now_millis}"
    try:
        shown = json.dumps(not_after, ensure_ascii=False, separators=(",", ":"),
                           sort_keys=True)
    except RecursionError:
        shown = "a deeply nested value"
    return "expired", f"invalid not_after {shown}"


def _bounded_cancel_reason(reason: str) -> str:
    """`reason` within the queue crate's 2,400 bytes, cut and marked.

    The reader refuses a lone surrogate, so one can only arrive
    from a document built in memory; replacing it keeps even
    that reason writable rather than raising out of the drain.
    """
    marker = "… [truncated]"
    encoded = reason.encode("utf-8", errors="replace")
    if len(encoded) <= 2400:
        return encoded.decode("utf-8")
    end = 2400 - len(marker.encode("utf-8"))
    return encoded[:end].decode("utf-8", errors="ignore") + marker


def _set_aside(root: str, source: str, document: dict[str, object],
               reason: str, detail: str, *,
               max_artifact_bytes: int | None = None) -> str:
    """Move the untyped item at `source` to ``cancelled/``, or remove it
    when the authoritative cancelled copy already exists (#2022).

    The queue crate's ``set_aside``, field for field, and it returns
    the identifier the file name carries: a lone misnamed item goes
    aside under the name a claim would have moved, not the one its
    document claims.
    """
    for field in ("possibly_submitted", "inflight_at", "paste_tracking",
                  "inflight_from", "paste_started_at", "delivery_claimed_at"):
        document.pop(field, None)
    document["delivery_state"] = "cancelled"
    document["cancel_reason"] = reason
    document["cancel_detail"] = _bounded_cancel_reason(detail)
    document["cancelled_at"] = time.time()
    _atomic_json(source, document, max_artifact_bytes=max_artifact_bytes)
    cancelled = os.path.join(root, "cancelled")
    os.makedirs(cancelled, mode=0o700, exist_ok=True)
    _validate_private_directory(cancelled, "queue state directory", tighten=True)
    destination = os.path.join(cancelled, os.path.basename(source))
    if os.path.lexists(destination):
        os.remove(source)
        _fsync_dir(os.path.dirname(source))
    else:
        _transition(source, destination, max_artifact_bytes=max_artifact_bytes)
    # The tombstone's work may be done now, as in Rust (#2640): the
    # item it named can never be typed, and leaving a spent one
    # would leave no item for a Rust drain to clear it with. Only a
    # spent one goes, since a live duplicate in another lane, or a
    # barrier filing whose release hasn't settled, still needs it.
    _remove_claim_lock(os.path.join(root, "inflight"), os.path.basename(source))
    _consume_spent_tombstone(root, os.path.basename(source))
    return os.path.basename(source).removesuffix(".json")


def _failure_document(
    failed_path: str, *, outcome: str, error: str, max_artifact_bytes: int | None,
) -> dict[str, object]:
    return {
        "artifact": os.path.basename(failed_path), "outcome": outcome,
        "error": _bounded_error(error, max_artifact_bytes), "failed_at": time.time(),
    }


def _failed_metadata(
    failed_path: str, *, outcome: str, error: str, max_artifact_bytes: int | None = None,
) -> None:
    _atomic_json(
        failed_path + ".error",
        _failure_document(failed_path, outcome=outcome, error=error, max_artifact_bytes=max_artifact_bytes),
        max_artifact_bytes=max_artifact_bytes,
    )


def _queue_copy_paths(root: str, message_id: str) -> list[tuple[str, str]]:
    """``(phase, path)`` for every copy of ``message_id``, in copies order."""
    filename = f"{message_id}.json"
    lanes = [
        ("pending", os.path.join(root, "inbox")),
        ("pending", os.path.join(root, "inbox.v2")),
        ("inflight", os.path.join(root, "inflight")),
        ("delivered", os.path.join(root, "processed")),
        ("failed", os.path.join(root, "failed")),
        ("cancelled", os.path.join(root, "cancelled")),
    ]
    lanes += [("failed", directory) for directory in _failed_directories(root)[1:]]
    return [(phase, os.path.join(directory, filename)) for phase, directory in lanes
            if os.path.lexists(os.path.join(directory, filename))]


def _load_queue_copy(
    path: str, message_id: str, max_artifact_bytes: int | None = None,
) -> dict[str, object]:
    """One copy's document, refused when it isn't the prompt its name claims.

    A missing ``id`` stays allowed, because the file name is what a
    claim moves and a dependency names; a present one that disagrees
    means the copy belongs to another prompt, so no settlement may
    move, merge or delete it under this name.
    """
    document = _load(path, max_artifact_bytes=max_artifact_bytes)
    found = document.get("id")
    if found is not None and found != message_id:
        raise _CopyIdMismatch(
            f'queue artifact {path} contains a different message id "{found}" than '
            f'its file name "{message_id}"; nothing was moved, so inspect the copy '
            "and remove or rename the one that isn't this prompt")
    return document


def _is_archive_copy(path: str) -> bool:
    return os.path.basename(os.path.dirname(path)).startswith("failed-archive-")


def _queue_copies_for(
    root: str, message_id: str, max_artifact_bytes: int | None = None,
) -> list[_StandingItem]:
    """Every copy of ``message_id``, as the queue crate reads them.

    Each phase in lifecycle order, then the dated failed archives.
    Older queues can hold several copies of one identifier — a
    resend that wrote ``failed/`` beside an archive, two archives,
    an in-flight claim beside a filing — so a decisive settlement
    names every copy it judged. A copy that can't be read is an
    error rather than an absence, because a settlement that can't
    read a duplicate mustn't delete or outrun it.
    """
    return [_StandingItem(message_id, path,
                          _load_queue_copy(path, message_id, max_artifact_bytes), phase)
            for phase, path in _queue_copy_paths(root, message_id)]


def _failed_filings_for(
    root: str, message_id: str, max_artifact_bytes: int | None = None,
) -> list[_StandingItem]:
    """The filings of ``message_id``, ``failed/`` then the archives.

    Copies in other lanes aren't read, so an unreadable item on its
    way to quarantine keeps its own error.
    """
    copies = []
    for directory in _failed_directories(root):
        path = os.path.join(directory, f"{message_id}.json")
        if os.path.lexists(path):
            copies.append(_StandingItem(
                message_id, path,
                _load_queue_copy(path, message_id, max_artifact_bytes), "failed"))
    return copies


def _merge_queue_copies(message_id: str, copies: list[_StandingItem]) -> dict[str, object]:
    """The one document several copies settle as, as in Rust.

    The first copy is the base, and the rest can only make the
    record more careful: typing stamps and possibly-submitted
    flags join, attempt counts take their maximum, an operator's
    release stands, and the reach verdict keeps the answer that
    bars the most. Copies that disagree on the prompt itself
    aren't one prompt, so they refuse rather than lose a copy.
    """
    if not copies:
        raise AgentDeliveryError(f"message {message_id} has no queue copy to settle")
    # ``typed_as`` isn't identity, because batch composition
    # legitimately changes the text one typing carried, and neither
    # is the sender, which is provenance rather than the prompt.
    # ``send_kind`` is identity, because copies two producers stamped
    # differently aren't provably one prompt. It's compared exactly
    # as written, so a kind this build doesn't know still has to
    # match itself, while an absent or null kind is a copy that
    # predates the stamp and loses to one that carries it.
    kind: object = None
    for field in ("id", "text", "raw_text", DELIVERY_ORDER, "raw_slash", "send_kind"):
        seen = [copy.document[field] for copy in copies if field in copy.document
                and not (field == "send_kind" and copy.document[field] is None)]
        if any(value != seen[0] for value in seen[1:]):
            raise AgentDeliveryError(
                f"message {message_id} has duplicate queue copies that disagree on "
                f"{field} ({', '.join(copy.path for copy in copies)}); nothing was "
                "moved, so inspect the copies and remove the one that isn't this prompt")
        if field == "send_kind" and seen:
            kind = seen[0]
    merged = dict(copies[0].document)
    for copy in copies[1:]:
        for field, value in copy.document.items():
            merged.setdefault(field, value)
    if kind is not None:
        merged["send_kind"] = kind
    else:
        merged.pop("send_kind", None)
    for field in ("possibly_submitted", "typing_began", "probable_misroute",
                  "recipient_changed"):
        if any(copy.document.get(field) is True for copy in copies):
            merged[field] = True
    for field in ("delivery_attempts", "tui_delivery_attempts", "stranded_passes",
                  "blocked_passes", "requeues"):
        counts = [copy.document[field] for copy in copies
                  if type(copy.document.get(field)) is int
                  and cast(int, copy.document[field]) >= 0]
        if counts:
            merged[field] = max(cast(list[int], counts))
    for field, earliest in (("queued_at", True), (DELIVERY_ORDER_HELD_AT, True),
                            ("delivery_failed_at", False), ("requeued_at", False)):
        times = [seconds for copy in copies
                 if (seconds := _finite_seconds(copy.document.get(field))) is not None]
        if times:
            merged[field] = min(times) if earliest else max(times)
    bounds = [copy.document["not_after"] for copy in copies
              if type(copy.document.get("not_after")) is int
              and cast(int, copy.document["not_after"]) >= 0]
    if bounds:
        merged["not_after"] = min(cast(list[int], bounds))
    # The latest release wins, with its own reason; a tie keeps the
    # first copy in copies order. Only a finite numeric stamp counts.
    releases = [(seconds, -at, copy) for at, copy in enumerate(copies)
                if (seconds := _finite_seconds(
                    copy.document.get(DELIVERY_ORDER_RELEASED_AT))) is not None]
    released = max(releases, key=lambda entry: (entry[0], entry[1]))[2] if releases else None
    if released is not None:
        merged[DELIVERY_ORDER_RELEASED_AT] = released.document[DELIVERY_ORDER_RELEASED_AT]
        if DELIVERY_ORDER_RELEASE_REASON in released.document:
            merged[DELIVERY_ORDER_RELEASE_REASON] = (
                released.document[DELIVERY_ORDER_RELEASE_REASON])
        else:
            merged.pop(DELIVERY_ORDER_RELEASE_REASON, None)
    misroutes = [copy.document["misroutes"] for copy in copies
                 if isinstance(copy.document.get("misroutes"), list)]
    if misroutes:
        merged["misroutes"] = max(cast(list[list[object]], misroutes), key=len)
    ranks = {REACHED_PROVEN: 3, REACHED_UNPROVEN: 2, REACHED_PROVEN_NOT: 1}
    ranked = [(ranks.get(reached_target_of(copy.document) or "", 0), -at, copy)
              for at, copy in enumerate(copies)]
    rank, _at, winner = max(ranked, key=lambda entry: (entry[0], entry[1]))
    if rank:
        for field in ("reached_target", "reached_pane", "reached_pane_evidence",
                      "reached_other"):
            if field in winner.document:
                merged[field] = winner.document[field]
            else:
                merged.pop(field, None)
        verdict = reached_target_of(winner.document)
        if verdict is not None:
            merged.setdefault("reached_target", verdict)
            merged.setdefault(
                "reached_pane", "no" if verdict == REACHED_PROVEN_NOT else "yes")
        if any(reached_target_of(copy.document) is not None
               and _is_legacy_reach(copy.document) for copy in copies):
            merged["reached_legacy"] = True
        else:
            merged.pop("reached_legacy", None)
    error = next((copy for copy in copies if str(
        copy.document.get("delivery_error") or "").startswith("out_of_attempts:")), None)
    if error is None:
        error = next((copy for copy in copies
                      if copy.document.get("possibly_submitted") is True
                      and "delivery_error" in copy.document), None)
    if error is not None:
        merged["delivery_error"] = error.document["delivery_error"]
    elif merged.get("possibly_submitted") is True:
        merged.pop("delivery_error", None)
    return merged


#: The stamps typing evidence reads, beside ``typing_began`` itself,
#: as the queue crate lists them.
_TYPING_EVIDENCE_KEYS = (
    "paste_started_at", "paste_written_at", "key_sent_at", "prompt_written_at",
    "stranded_at", "second_enter_at", "typed_as", "paste_label",
)


def _typing_may_have_reached(document: dict[str, object]) -> bool:
    """Whether typing may already have reached ``document``, as in Rust.

    Its typing-evidence stamps, or the ``possibly_submitted`` flag
    alone: a copy can carry the flag with no stamp beside it, and it
    is no more typeable for lacking the stamps.
    """
    return (document.get("typing_began") is True
            or any(key in document for key in _TYPING_EVIDENCE_KEYS)
            or document.get("possibly_submitted") is True)


def _decisive_filing(message_id: str, filings: list[_StandingItem]) -> bool:
    """Whether these filings bar a fresh pending copy from typing.

    Any copy in ``failed/`` itself does, and so does any barrier
    filing however safe it looks, because a drain mustn't invent the
    requeue only a same-id resend's proven non-arrival may make. A
    safe ordinary archive alone — proven not to have arrived, with
    no attempt-bound error — doesn't: the acknowledgement already
    settled it, and delivery consolidation removes it when the
    pending copy types. A possibly-submitted or typed ordinary
    archive still holds, since typing the duplicate could duplicate
    work the archive can't prove never landed.
    """
    if not filings:
        return False
    if any(not _is_archive_copy(copy.path) for copy in filings):
        return True
    if any(_barrier_rank(copy.document, message_id) is not None for copy in filings):
        return True
    merged = _merge_queue_copies(message_id, filings)
    error = merged.get("delivery_error")
    if isinstance(error, str) and error.startswith("out_of_attempts:"):
        return True
    verdict = reached_target_of(merged)
    return (verdict in (REACHED_PROVEN, REACHED_UNPROVEN)
            or (_typing_may_have_reached(merged) and verdict != REACHED_PROVEN_NOT))


def _copies_state(
    message_id: str, copies: list[_StandingItem], *, any_filing: bool = False,
    archives_alone_failed: bool = False,
) -> tuple[str, dict[str, object], str] | None:
    """The one state a judged set of copies answers as, in both editions.

    In flight first, since a drain may be typing it now, then the
    processed record, then a decisive filing, a cancelled copy, and
    only then pending. Internal work counts any filing, archives
    included, as it always has, and a receipt answers archives alone
    as the acknowledged failure they are. The caller merges the
    whole set for identity first; a set of non-decisive archives with
    nothing beside them answers ``None`` here.
    """
    filings = [copy for copy in copies if copy.phase == "failed"]
    for phase in ("inflight", "delivered"):
        copy = next((item for item in copies if item.phase == phase), None)
        if copy is not None:
            return phase, copy.document, copy.path
    if filings and (any_filing or _decisive_filing(message_id, filings)
                    or (archives_alone_failed and len(filings) == len(copies))):
        others = [copy for copy in copies if copy.phase != "failed"]
        return ("failed", _merge_queue_copies(message_id, [*filings, *others]),
                filings[0].path)
    cancelled = next((copy for copy in copies if copy.phase == "cancelled"), None)
    if cancelled is not None:
        return "cancelled", cancelled.document, cancelled.path
    pending = [copy for copy in copies if copy.phase == "pending"]
    if pending:
        return "pending", _merge_queue_copies(message_id, pending), pending[0].path
    return None


def _remove_queue_copy(path: str) -> None:
    """Remove one copy and its sidecar; a copy already gone is done."""
    changed = False
    for target in (path, path + ".error"):
        try:
            os.unlink(target)
            changed = True
        except FileNotFoundError:
            pass
    if changed:
        _fsync_dir(os.path.dirname(path))


def _transition_into_failed(
    root: str, path: str, *, max_artifact_bytes: int | None = None,
) -> str:
    """File ``path`` in ``failed/``, consolidating every filing copy.

    The caller wrote the final document first and holds the delivery
    lock. A plain rename would refuse the destination forever when
    ``failed/`` already holds the identifier, and would leave an
    archive holding beside a new filing when it doesn't. An
    unreadable item with no duplicate keeps the old quarantine
    exactly, since its bytes are the record.
    """
    filename = os.path.basename(path)
    message_id = filename[:-5] if filename.endswith(".json") else filename
    destination = os.path.join(root, "failed", filename)
    filings = [copy for copy in _failed_filings_for(root, message_id, max_artifact_bytes)
               if copy.path != path]
    if not filings:
        _transition(path, destination, max_artifact_bytes=max_artifact_bytes)
        return destination
    source = _StandingItem(
        message_id, path, _load_queue_copy(path, message_id, max_artifact_bytes), "failed")
    copies = [*filings, source] if filings[0].path == destination else [source, *filings]
    merged = _merge_queue_copies(message_id, copies)
    if os.path.isfile(destination):
        _atomic_json(destination, merged, max_artifact_bytes=max_artifact_bytes)
        _remove_queue_copy(path)
    else:
        _atomic_json(path, merged, max_artifact_bytes=max_artifact_bytes)
        _transition(path, destination, max_artifact_bytes=max_artifact_bytes)
    for copy in filings:
        if copy.path != destination:
            _remove_queue_copy(copy.path)
    return destination


def _transition_into_processed(
    root: str, path: str, *, max_artifact_bytes: int | None = None,
) -> str:
    """File the delivered item at ``path``, removing stale copies.

    A confirmed delivery outranks a filing, a pending duplicate and
    a cancelled copy. The copies are checked against the delivered
    record before anything moves, though, so a duplicate that isn't
    this prompt refuses rather than vanishing, and an in-flight
    copy other than ``path`` refuses because a drain may be typing
    it now. The caller holds the delivery lock.
    """
    filename = os.path.basename(path)
    message_id = filename[:-5] if filename.endswith(".json") else filename
    destination = os.path.join(root, "processed", filename)
    # A lone delivery moves without a reread: the drain may have
    # written a stamp JSON can't read back, and a rename never cared.
    standing = [
        os.path.join(directory, filename)
        for directory in (
            *(os.path.join(root, lane) for lane in (
                "inbox", "inbox.v2", "inflight", "processed", "failed", "cancelled")),
            *_failed_directories(root)[1:])
        if os.path.lexists(os.path.join(directory, filename))]
    if standing == [path] and not os.path.lexists(
            os.path.join(root, "cancel", filename)):
        _transition(path, destination, max_artifact_bytes=max_artifact_bytes)
        return destination
    copies = _queue_copies_for(root, message_id, max_artifact_bytes)
    source = next((copy for copy in copies if copy.path == path), None)
    if source is None:
        source = _StandingItem(
            message_id, path, _load_queue_copy(path, message_id, max_artifact_bytes),
            "delivered")
    inflight = next((copy for copy in copies
                     if copy.phase == "inflight" and copy.path != path), None)
    if inflight is not None:
        raise AgentDeliveryError(
            f"message {message_id} also stands in flight at {inflight.path}, so its "
            "delivery can't settle the other copies yet; nothing was moved")
    _merge_queue_copies(
        message_id, [source, *[copy for copy in copies if copy.path != path]])
    _record_holds_before_consolidation(root, message_id, copies, max_artifact_bytes)
    if os.path.isfile(destination) and destination != path:
        _remove_queue_copy(path)
    elif destination != path:
        _transition(path, destination, max_artifact_bytes=max_artifact_bytes)
    for copy in copies:
        if copy.path not in (path, destination):
            _remove_queue_copy(copy.path)
    # Only the processed record stands now, so the tombstone is
    # spent; the state check keeps a copy that arrived meanwhile
    # from losing its tombstone to this move.
    _consume_spent_tombstone(root, filename)
    return destination


def _settle_processed_copies(
    root: str, message_id: str, max_artifact_bytes: int | None = None,
) -> bool:
    """Remove stale copies beside a processed record; any stood there?

    The caller holds the delivery lock, or the manager's lock where
    this edition's send paths take that instead. An in-flight copy
    is left to its drain.
    """
    copies = _queue_copies_for(root, message_id, max_artifact_bytes)
    processed = next((copy for copy in copies if copy.phase == "delivered"), None)
    if processed is None or any(copy.phase == "inflight" for copy in copies):
        return False
    stale = len(copies) > 1 or os.path.isfile(
        os.path.join(root, "cancel", f"{message_id}.json"))
    if stale:
        _merge_queue_copies(message_id, copies)
        _record_delivery_order_holds(root, max_artifact_bytes)
        _transition_into_processed(
            root, processed.path, max_artifact_bytes=max_artifact_bytes)
    return stale


@dataclass(frozen=True)
class _PendingJudgment:
    """What every copy of a pending prompt, judged whole, allows.

    ``settled`` typed nothing because a processed record took the
    set, ``retired`` carries its pending copy on to the caller's
    count parse and set-aside reading, ``held`` holds this item
    alone (other work may pass an ordinary hold, while the barrier
    gate still holds behind it), and
    ``clear`` carries the one pending copy that may proceed.
    """

    kind: str  # "settled", "retired", "held" or "clear"
    detail: str = ""
    path: str = ""
    document: dict[str, object] | None = None


def _duplicate_hold_detail(
    root: str, message_id: str, copies: list[_StandingItem],
) -> str | None:
    """Why a claim or a decisive filing holds these copies, when one does.

    The judgment's own order, with nothing written: a processed
    record with no claim in flight settles the set and a retirement
    is the escape beside a filing, so neither answers as a hold
    here, whatever else stands beside it. The claim and the drain's
    closing rescan share this reading, and Rust's
    ``classify_pending_claim`` gives the same answer in these words.
    """
    inflight = next((copy for copy in copies if copy.phase == "inflight"), None)
    if any(copy.phase == "delivered" for copy in copies) and inflight is None:
        return None
    if (os.path.lexists(os.path.join(root, "cancel", f"{message_id}.json"))
            or any(copy.phase == "cancelled" for copy in copies)):
        return None
    if inflight is not None:
        return (f"held by duplicate queue copies: {message_id} also stands in flight "
                f"({inflight.path}), so this drain won't type its pending copy; wait "
                "for that claim to settle, then drain again")
    filings = [copy for copy in copies if copy.phase == "failed"]
    if _decisive_filing(message_id, filings):
        return (f"held by duplicate queue copies: {message_id} also stands filed "
                f"failed ({', '.join(copy.path for copy in filings)}), so this drain "
                "won't type its pending copy; resend under the same id to recheck "
                "arrival, or cancel it with the Rust edition's cancel verb")
    return None


def _pending_duplicate_hold(
    root: str, message_id: str, max_artifact_bytes: int | None = None,
) -> str | None:
    """The duplicate hold on a pending prompt, reading without writing.

    Rust's ``pending_duplicate_hold``, for the rescan that names a
    hold the drain never reached: a set the claim would settle,
    retire or refuse by name isn't a hold, because that claim still
    has work to do there, and a torn copy answers ``None`` rather
    than hiding the holds behind it or erroring a drain that never
    visited it.
    """
    try:
        if not _has_duplicate_copies(root, message_id):
            return None
        copies = _queue_copies_for(root, message_id, max_artifact_bytes)
        _merge_queue_copies(message_id, copies)
    except (AgentDeliveryError, OSError):
        return None
    if not any(copy.phase == "pending" for copy in copies):
        return None
    return _duplicate_hold_detail(root, message_id, copies)


def _judge_pending_copies(
    root: str, message_id: str, max_artifact_bytes: int | None = None, *,
    canonicalize: bool = False,
) -> _PendingJudgment:
    """Judge a pending prompt against every copy, delivery lock held.

    The whole set merges for identity first, so a torn, disagreeing
    or id-mismatched duplicate errors by name with nothing written
    or moved. A processed record with no claim in flight then
    settles the set (held work takes its stamps first), retirement
    stays the escape beside a filing, and a claim or a decisive
    filing holds this item rather than erroring the drain, because
    typing its pending copy could type work that's already typed or
    being typed. A clear set merges only its pending copies: a safe
    archive's filing stamps must never ride into the copy that types.

    A claim won't type a set with an ``inbox.v2/`` copy in it, which
    is the race the drain's initial lane check can't see. Expiry
    canonicalizes two pending lanes instead, as Rust does, since
    setting one copy aside while the other stayed pending would
    lose the bound entirely.
    """
    copies = _queue_copies_for(root, message_id, max_artifact_bytes)
    _merge_queue_copies(message_id, copies)
    pending = [copy for copy in copies if copy.phase == "pending"]
    if not pending:
        raise AgentDeliveryError(f"message {message_id} has no pending queue copy")
    inflight = next((copy for copy in copies if copy.phase == "inflight"), None)
    if any(copy.phase == "delivered" for copy in copies) and inflight is None:
        _settle_processed_copies(root, message_id, max_artifact_bytes)
        return _PendingJudgment("settled")
    if (os.path.lexists(os.path.join(root, "cancel", f"{message_id}.json"))
            or any(copy.phase == "cancelled" for copy in copies)):
        return _PendingJudgment("retired", path=pending[0].path,
                                document=pending[0].document)
    held = _duplicate_hold_detail(root, message_id, copies)
    if held is not None:
        return _PendingJudgment("held", held)
    if len(pending) == 1:
        return _PendingJudgment("clear", path=pending[0].path,
                                document=pending[0].document)
    if not canonicalize:
        # Two pending lanes in this edition means inbox/ and
        # inbox.v2/, and only the Rust edition honours the second.
        _refuse_queue_lanes(root)
        raise AgentDeliveryError(
            f"queue {root} holds {message_id} in inbox.v2/: only the Rust "
            "edition of agentctl honours it")
    document = _merge_queue_copies(message_id, pending)
    if DELIVERY_ORDER in document:
        for field in ("not_after", "supersede_key", "raw_slash"):
            if document.get(field) is not None:
                raise AgentDeliveryError(
                    f"message {message_id} has pending queue copies that merge into "
                    f"a delivery_order item carrying {field} "
                    f"({', '.join(copy.path for copy in pending)}); nothing was "
                    "moved, so inspect the copies and remove the one that isn't "
                    "this prompt")
    lane = ("inbox" if DELIVERY_ORDER in document
            else "inbox.v2" if any(
                os.path.basename(os.path.dirname(copy.path)) == "inbox.v2"
                for copy in pending)
            else "inbox")
    destination = os.path.join(root, lane, f"{message_id}.json")
    document["delivery_state"] = "pending"
    os.makedirs(os.path.dirname(destination), mode=0o700, exist_ok=True)
    _atomic_json(destination, document, max_artifact_bytes=max_artifact_bytes)
    for copy in pending:
        if copy.path != destination:
            _remove_queue_copy(copy.path)
    return _PendingJudgment("clear", path=destination, document=document)


def _has_duplicate_copies(root: str, message_id: str) -> bool:
    """Whether anything beside one pending copy needs judging."""
    return (len(_queue_copy_paths(root, message_id)) > 1
            or os.path.lexists(os.path.join(root, "cancel", f"{message_id}.json")))


def _settle_processed_failed_barriers(
    root: str, max_artifact_bytes: int | None = None,
) -> list[str]:
    """Settle failed barriers a processed record already answers.

    The proof scan only sees holding barriers, and only when the
    target resolves, so a released archive beside a processed
    record (or any such barrier while the pane can't be read) used
    to wait for a cancel. This scan runs at the start of a drain
    instead and needs no target at all. A filing no reader can parse
    ranks as no barrier, as the gate has it; once a readable barrier
    names the id, every copy is judged whole before anything moves.
    """
    settled: list[str] = []
    identifiers: list[str] = []
    for directory in _failed_directories(root):
        try:
            names = sorted(os.listdir(directory))
        except OSError:
            continue
        for name in names:
            if (name.endswith(".json") and _MESSAGE_ID.fullmatch(name[:-5]) is not None
                    and name[:-5] not in identifiers):
                try:
                    document = _load(os.path.join(directory, name),
                                     max_artifact_bytes=max_artifact_bytes)
                except (AgentDeliveryError, OSError):
                    continue
                if _barrier_rank(document, name[:-5]) is not None:
                    identifiers.append(name[:-5])
    for identifier in identifiers:
        filename = f"{identifier}.json"
        if (not os.path.lexists(os.path.join(root, "processed", filename))
                or os.path.lexists(os.path.join(root, "inflight", filename))):
            continue
        copies = _queue_copies_for(root, identifier, max_artifact_bytes)
        _merge_queue_copies(identifier, copies)
        if _settle_processed_copies(root, identifier, max_artifact_bytes):
            settled.append(identifier)
    return settled


def _quarantine_raw(
    path: str, failed: str, *, outcome: str, error: str, max_artifact_bytes: int | None = None,
) -> str:
    """Preserve malformed bytes exactly, add separate durable metadata, and advance FIFO."""
    basename = os.path.basename(path)
    destination = os.path.join(failed, basename)
    metadata = _failure_document(
        destination, outcome=outcome, error=error, max_artifact_bytes=max_artifact_bytes,
    )
    if max_artifact_bytes is not None:
        _serialized_json(metadata, max_artifact_bytes)
    destination = _transition_into_failed(
        os.path.dirname(failed), path, max_artifact_bytes=max_artifact_bytes)
    _atomic_json(destination + ".error", metadata, max_artifact_bytes=max_artifact_bytes)
    return basename[:-5] if basename.endswith(".json") else basename


def _claim_lock_path(inflight: str, filename: str) -> str:
    """The per-item claim lock of an inflight item (#1480, Rust parity)."""
    return os.path.join(inflight, filename + ".claim")


def _claim_owner_alive(inflight: str, filename: str) -> bool:
    """Whether a live drain holds the claim lock of an inflight item."""
    try:
        descriptor = os.open(_claim_lock_path(inflight, filename), os.O_RDWR)
    except OSError:
        return False
    try:
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
        fcntl.flock(descriptor, fcntl.LOCK_UN)
        return False
    finally:
        os.close(descriptor)


def _take_claim_lock(inflight: str, filename: str) -> int | None:
    """Take the claim lock for an inflight item; ``None`` when a live drain holds it."""
    descriptor = os.open(
        _claim_lock_path(inflight, filename),
        os.O_RDWR | os.O_CREAT, 0o600,
    )
    try:
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        os.close(descriptor)
        return None
    except BaseException:
        os.close(descriptor)
        raise
    return descriptor


def _remove_claim_lock(inflight: str, filename: str) -> None:
    try:
        os.unlink(_claim_lock_path(inflight, filename))
    except OSError:
        pass


#: Whether a filed prompt reached its target pane, in three states (#2875): ``proven``
#: (a resend would duplicate it), ``proven_not`` (a resend is safe), or ``unproven``
#: (only a same-id recheck may decide). The two-state ``reached_pane`` field maps
#: ``unproven`` to ``"yes"`` so readers of only that field never invite a blind
#: resend; new readers read ``reached_target`` first. Reading the two-state field
#: back is conservative the other way: a ``"yes"`` is proven, but a ``"no"`` with no
#: ``reached_target`` is only unproven, because the binary writers that wrote it
#: collapsed unproven into ``"no"``.
REACHED_PROVEN = "proven"
REACHED_PROVEN_NOT = "proven_not"
REACHED_UNPROVEN = "unproven"

#: Input stamps a drain records when Herdr confirms an input effect.
_WRITTEN_STAMPS = ("paste_written_at", "key_sent_at", "prompt_written_at")


def token_marker(token: str) -> str:
    """A generation token's public marker, ``sha256:<12 hex>`` (#2743 convention)."""
    return "sha256:" + hashlib.sha256(token.encode("utf-8")).hexdigest()[:12]


def reached_target_of(document: dict[str, object]) -> str | None:
    """A document's three-state reach verdict, or ``None`` when it records none."""
    verdict = document.get("reached_target")
    if verdict in (REACHED_PROVEN, REACHED_PROVEN_NOT, REACHED_UNPROVEN):
        return str(verdict)
    legacy = document.get("reached_pane")
    if legacy == "yes":
        return REACHED_PROVEN
    if isinstance(legacy, str):
        # A legacy "no" also covered the unproven cases, so it proves nothing.
        return REACHED_UNPROVEN
    return None


def _is_legacy_reach(document: dict[str, object]) -> bool:
    """Whether a reach record carries no three-state verdict (#2874/#2875).

    No valid ``reached_target``, or a recheck's verdict recorded over such a
    filing, which carries ``reached_legacy`` so the provenance survives the
    recording. Such a record's recheck may prove arrival but never
    non-arrival from absence.
    """
    if document.get("reached_legacy") is True:
        return True
    return document.get("reached_target") not in (
        REACHED_PROVEN, REACHED_PROVEN_NOT, REACHED_UNPROVEN)


def _record_reach(
    document: dict[str, object], verdict: str, evidence: str, pane: str, *,
    reached_other: str | None = None, typing_began: bool = False, legacy: bool = False,
) -> None:
    """Record a reach verdict on a failed item, in both persisted shapes (#2875)."""
    document["reached_target"] = verdict
    document["reached_pane"] = "no" if verdict == REACHED_PROVEN_NOT else "yes"
    document["reached_pane_evidence"] = evidence
    document["delivery_pane"] = pane
    if reached_other:
        document["reached_other"] = reached_other
    if typing_began:
        document["typing_began"] = True
    if legacy:
        document["reached_legacy"] = True


def _fresh_peer_in(detail: str) -> str | None:
    """The one peer a probable-misroute detail names as newly showing the prompt."""
    fresh = re.findall(r"'([^']+)': 'fresh'", detail)
    fresh += re.findall(r'"([^"]+)":\s*"fresh"', detail)
    return fresh[0] if len(fresh) == 1 else None


#: Scrollback tail a transcript proof reads when the visible screen does not
#: show the prompt (#2875 G4): a prompt taken into a turn with more output
#: than the visible screen holds has scrolled its echo past the visible rows,
#: where the Rust edition's harness-transcript proof still finds it. The
#: scrollback tail is this edition's reach for the same proof.
_SCROLLBACK_PROOF_LINES = 4000


def _baseline_of(
    document: dict[str, object],
) -> tuple[int | None, int | None] | None:
    """The pre-typing transcript counts a filing recorded (#2874/#2875).

    ``None`` when the filing carries no baseline record: its recheck keeps
    the presence semantics (a prompt showing above the composer proves
    arrival, never non-arrival from absence). A recorded baseline's legs are
    ``None`` where that leg could not be read before typing.
    """
    raw = document.get("transcript_baseline")
    if not isinstance(raw, dict):
        return None

    def leg(key: str) -> int | None:
        value = raw.get(key)
        return value if isinstance(value, int) and not isinstance(value, bool) and value >= 0 else None

    return (leg("visible"), leg("scrollback"))


def _read_visible_screen(client: HerdrClient, pane_id: str) -> str:
    """The visible rows with styling retained, for composer inspection."""
    read_screen = getattr(client, "read_screen", None)
    if callable(read_screen):
        return str(read_screen(pane_id))
    return client.read(pane_id, source="visible", lines=200)


def _visible_state(
    client: HerdrClient, info: AgentPaneInfo, typed: str,
) -> tuple[bool | None, int | None]:
    """``(composer holds the prompt, visible transcript copies)`` for one target.

    Copies count only where typed input lands above the composer (the
    read-back fingerprint regions): words a command printed into tool
    output are no evidence a paste landed (#2874/#2875).
    """
    from agentctl.submission import _composer_is_this_text, composer_view, transcript_input_count

    # Best-effort (#2874): proof reads degrade to ``None`` on any failure —
    # a client without visible-source support, a transport error, or a
    # screen shape the composer model cannot read — and never raise out of
    # a drain, a verdict, or a recheck.
    try:
        screen = _read_visible_screen(client, info.pane_id)
        view = composer_view(info.agent or "", screen)
        if view is None:
            return None, None
        return _composer_is_this_text(view, typed), transcript_input_count(view, typed)
    except Exception:
        return None, None


def _scrollback_count(
    client: HerdrClient, info: AgentPaneInfo, typed: str,
) -> int | None:
    """Transcript copies in the scrollback tail, or ``None`` when unreadable (#2875 G4)."""
    from agentctl.submission import composer_view, transcript_input_count

    try:
        scrollback = client.read(
            info.pane_id, source="recent-unwrapped", lines=_SCROLLBACK_PROOF_LINES)
        if not scrollback:
            scrollback = client.read(
                info.pane_id, source="recent", lines=_SCROLLBACK_PROOF_LINES)
        view = composer_view(info.agent or "", str(scrollback))
        return None if view is None else transcript_input_count(view, typed)
    except Exception:
        return None


def _capture_transcript_baseline(
    client: HerdrClient, info: AgentPaneInfo, typed: str,
) -> dict[str, object]:
    """The transcript evidence before typing (#2874/#2875).

    Recorded durably with the inflight barrier, so a later verdict can tell a
    copy this delivery added above the composer from an identical prompt an
    earlier send already left there: only a count that rose proves this
    delivery was taken, and staged composer text never counts.
    """
    _holds, visible = _visible_state(client, info, typed)
    scrollback = _scrollback_count(client, info, typed) if visible is not None else None
    return {"visible": visible, "scrollback": scrollback}


def _composer_state(
    client: HerdrClient, info: AgentPaneInfo, typed: str,
    baseline: tuple[int | None, int | None] | None = None,
) -> tuple[bool | None, bool, bool]:
    """``(holds, newly in transcript, blocks non-arrival)`` for one target.

    The composer is read from the visible screen, where it sits. The
    transcript region is read there first and, when no new copy shows there,
    in the scrollback tail: a taken prompt whose turn produced more than a
    screen of output has scrolled out of the visible rows but not out of
    scrollback (#2875 G4). A copy is *new* only when its count rose over the
    pre-typing ``baseline`` (#2874/#2875): the same prompt text an earlier
    send left above the composer proves nothing for this delivery. A filing
    with no recorded baseline keeps the presence semantics: showing
    at all is new. ``blocks non-arrival`` is set when a copy shows on a leg
    whose baseline could not be read, so neither arrival nor non-arrival
    can be proved from it. ``None`` for the composer when the visible screen
    cannot be read or no composer is recognisable.
    """
    holds, visible = _visible_state(client, info, typed)
    if visible is None:
        return None, False, False
    if baseline is None:
        if visible > 0:
            return holds, True, False
        scrollback = _scrollback_count(client, info, typed)
        present = scrollback is not None and scrollback > 0
        return holds, present, False
    base_visible, base_scrollback = baseline
    if base_visible is not None and visible > base_visible:
        return holds, True, False
    scrollback = _scrollback_count(client, info, typed)
    if base_scrollback is not None and scrollback is not None and scrollback > base_scrollback:
        return holds, True, False
    blocks = (base_visible is None and visible > 0) or (
        base_scrollback is None and scrollback is not None and scrollback > 0
    )
    return holds, False, blocks


def _reached_pane(
    client: HerdrClient, info: AgentPaneInfo, typed: str,
    document: dict[str, object], detail: str, *, probable_misroute: bool,
    recipient_changed: bool = False,
) -> tuple[str, str, str | None]:
    """The three-state reach verdict for a delivery about to be filed failed (#2875).

    A misroute is proven-not for the target and names the other pane; a prompt in the
    composer or in the transcript region above it, or one a recorded input stamp
    confirms, is proven; an ambiguous atomic submission whose composer was read and
    holds neither the prompt nor its transcript echo, on a screen settled between two
    reads, is proven-not; anything unreadable stays unproven. A recipient
    change is unproven either way (#1596 readback-composer-raw-clients):
    the swap may have followed the original taking the prompt or preceded
    the replacement taking it, and pane evidence cannot tell those apart.
    """
    pane = info.pane_id
    if probable_misroute:
        return (
            REACHED_PROVEN_NOT,
            f"it did not reach the intended program in pane {pane}: {detail[:300]}",
            _fresh_peer_in(detail),
        )
    if recipient_changed:
        return (
            REACHED_UNPROVEN,
            f"pane {pane} stopped holding the verified recipient around the submission, "
            "so its screen and input stamps cannot say which program took the prompt",
            None,
        )
    written = [field for field in _WRITTEN_STAMPS if field in document]
    baseline = _baseline_of(document)
    holds, in_transcript, _blocks = _composer_state(client, info, typed, baseline)
    if holds:
        return REACHED_PROVEN, f"the prompt sits unsubmitted in the composer of pane {pane}", None
    if in_transcript:
        return REACHED_PROVEN, f"pane {pane} shows the prompt above its composer, taken", None
    if "prompt_written_at" in written:
        return REACHED_PROVEN, f"Herdr confirmed the prompt and its submission key in pane {pane}", None
    if "paste_written_at" in written:
        key = " and a key after it" if "key_sent_at" in written else ""
        return REACHED_PROVEN, f"Herdr confirmed the paste{key} in pane {pane}", None
    if "key_sent_at" in written:
        return (
            REACHED_PROVEN,
            f"Herdr confirmed a key in pane {pane} on the prompt an earlier pass typed there",
            None,
        )
    typing_began = bool(
        document.get("typing_began") or "paste_started_at" in document or written
        or document.get("possibly_submitted") is True
    )
    if not typing_began:
        return REACHED_PROVEN_NOT, f"nothing was typed into pane {pane}", None
    if holds is False:
        # A settled second look: the text is neither staged nor newly taken,
        # so the submission was cut before it landed. A copy showing on a leg
        # whose baseline could not be read blocks that verdict: it may be
        # this delivery's, or an earlier send's identical text.
        time.sleep(0.05)
        holds_again, transcript_again, blocks_again = _composer_state(
            client, info, typed, baseline)
        if holds_again:
            return REACHED_PROVEN, f"the prompt sits unsubmitted in the composer of pane {pane}", None
        if transcript_again:
            return REACHED_PROVEN, f"pane {pane} shows the prompt above its composer, taken", None
        if holds_again is False and not blocks_again:
            return (
                REACHED_PROVEN_NOT,
                f"the submission to pane {pane} was cut before it landed, and its settled "
                "composer and transcript region do not hold the prompt",
                None,
            )
    return (
        REACHED_UNPROVEN,
        f"the submission to pane {pane} ended ambiguously and its composer could not be "
        "read, so whether the text reached the pane is unproven",
        None,
    )


def _attempt_bound_filing(document: dict[str, object]) -> bool:
    """Whether this filing reached the queue's delivery-attempt bound.

    An ``out_of_attempts:`` filing, or a possibly-submitted one whose
    recorded attempts reached the default bound. A never-typed filing
    at the same count isn't one, because a resend of it stays safe.
    """
    error = document.get("delivery_error")
    if isinstance(error, str) and error.startswith("out_of_attempts:"):
        return True
    attempts = document.get("delivery_attempts", document.get("tui_delivery_attempts"))
    return (document.get("possibly_submitted") is True
            and type(attempts) is int and attempts >= DEFAULT_MAX_ATTEMPTS)


def arrival_recheck(
    client: HerdrClient, info: AgentPaneInfo, document: dict[str, object],
    *, probable_misroute: bool | None = None, screen_proof_allowed: bool = True,
) -> tuple[str | None, str, str]:
    """``_arrival_recheck``, with proof reads best-effort (#2874).

    Any failure while rechecking degrades to unproven (a recorded proven
    verdict stands): a recheck never raises out of a drain, a verdict, or
    a resend, whatever shape the client's read failure takes.
    """
    try:
        return _arrival_recheck(
            client, info, document,
            probable_misroute=probable_misroute,
            screen_proof_allowed=screen_proof_allowed,
        )
    except Exception:
        if reached_target_of(document) == REACHED_PROVEN:
            recorded = str(document.get("reached_pane_evidence") or "")
            return None, REACHED_PROVEN, recorded or (
                f"pane {info.pane_id} recorded the prompt reached; "
                "the recheck could not be read"
            )
        return None, REACHED_UNPROVEN, (
            f"the submission to pane {info.pane_id} could not be rechecked, "
            "so whether the text reached the pane is unproven"
        )


def _arrival_recheck(
    client: HerdrClient, info: AgentPaneInfo, document: dict[str, object],
    *, probable_misroute: bool | None = None, screen_proof_allowed: bool = True,
) -> tuple[str | None, str, str]:
    """Recheck a failed filing's arrival evidence (#2874/#2875).

    Returns ``(proof, verdict, evidence)``: the transcript proof when the
    target shows the prompt taken (visible screen or scrollback tail), else
    the three-state verdict. Only ``proven_not`` lets a same-id resend
    requeue. A filing whose reach record carries only the two-state field
    (a ``reached_pane: "no"`` with no three-state verdict) may prove arrival
    but never non-arrival from absence: a computed ``proven_not`` stands
    down to ``unproven`` unless positive wrong-pane evidence (a peer newly
    showing the prompt) decides it, and a proven verdict on such a record
    is never talked down by a later unreadable composer. An attempt-bound
    filing never qualifies for a requeue either: transcript proof can
    still reclassify it and a composer holding the prompt still proves
    arrival, but no later look proves non-arrival, because earlier
    attempts may have typed what the latest look can't see.

    The screen proof is pane-level evidence, so it never overrides a
    probable-misroute verdict: the prompt showing in the pane does not say
    which program in it took the prompt, and only program-level evidence
    (the harness transcript) rescues a misroute filing. A filing recorded
    ``"recipient_changed": true`` bars the same pane evidence, in this
    recheck as at filing time (#1596 readback-composer-raw-clients): a
    replacement showing the copy later verifies nothing, and its absence
    proves no non-arrival. The field is additive and absent unless true,
    so readers that predate it parse the filing, and its ``unproven``
    verdict keeps the two-state ``reached_pane`` at ``"yes"`` for them.
    """
    if "raw_slash" in document:
        # #2838: only the Rust edition proved, typed and can judge a bare
        # slash command. Its echo on screen is not arrival and absence is
        # not non-arrival, so this edition never proves one either way --
        # a typed or misrouted filing must not be reclassified delivered
        # or requeued for a later Rust drain to type again.
        return None, REACHED_UNPROVEN, (
            "a raw_slash command is the Rust edition's to recheck; this "
            "edition proves it neither delivered nor undelivered"
        )
    if probable_misroute is None:
        probable_misroute = document.get("probable_misroute") is True
    # The one caller that bars the screen proof in memory is the filing
    # drain that just saw the recipient change, before it persists it.
    recipient_changed = document.get("recipient_changed") is True or not screen_proof_allowed
    typed = str(document.get("typed_as") or document.get("text") or "")
    if not probable_misroute and not recipient_changed:
        holds, in_transcript, _blocks = _composer_state(
            client, info, typed, _baseline_of(document))
        if in_transcript and not holds:
            return (
                f"pane {info.pane_id} shows the prompt above its composer, taken",
                REACHED_PROVEN,
                f"pane {info.pane_id} shows the prompt above its composer, taken",
            )
    detail = str(document.get("delivery_error") or "")
    verdict, evidence, other = _reached_pane(
        client, info, typed, document, detail,
        probable_misroute=probable_misroute, recipient_changed=recipient_changed,
    )
    # Arrival is not delivery: a prompt staged in the composer, or one a written
    # stamp confirms, reached the pane but was not necessarily taken. Only the
    # transcript region showing it above the composer proves delivery, so only
    # that reclassifies (the Rust edition's harness-transcript proof likewise).
    if verdict == REACHED_PROVEN:
        return None, verdict, evidence
    if _attempt_bound_filing(document) and verdict == REACHED_PROVEN_NOT \
            and not (_is_legacy_reach(document)
                     and reached_target_of(document) == REACHED_PROVEN):
        # The look above judges the latest attempt, wrong-pane evidence
        # included, and an earlier one may have typed what has since
        # scrolled away or what the baseline already counted.
        return None, REACHED_UNPROVEN, (
            "this filing reached the delivery-attempt bound, so a later look cannot "
            "prove non-arrival: earlier attempts may have typed; " + evidence
        )
    if _is_legacy_reach(document) and (probable_misroute or not recipient_changed):
        if reached_target_of(document) == REACHED_PROVEN:
            recorded_evidence = str(document.get("reached_pane_evidence") or "")
            return None, REACHED_PROVEN, recorded_evidence or evidence
        if verdict == REACHED_PROVEN_NOT and other is None:
            return None, REACHED_UNPROVEN, (
                "this filing's reach record predates the three-state verdict and "
                "cannot prove non-arrival; " + evidence
            )
    return None, verdict, evidence


def _recovered_reach(document: dict[str, object]) -> tuple[str, str]:
    """The verdict a recovered inflight item's own stamps prove (#2874)."""
    if "prompt_written_at" in document:
        return REACHED_PROVEN, (
            "the delivery that died recorded Herdr confirming the prompt and its "
            "submission key in the target pane before it stopped"
        )
    if "paste_written_at" in document:
        key = " and a key after it" if "key_sent_at" in document else ""
        return REACHED_PROVEN, (
            f"the delivery that died recorded Herdr confirming the paste{key} in the "
            "target pane before it stopped"
        )
    if "key_sent_at" in document:
        return REACHED_PROVEN, (
            "the delivery that died recorded Herdr confirming a key in the target pane "
            "on the prompt an earlier pass typed there"
        )
    if "paste_started_at" in document:
        return REACHED_UNPROVEN, (
            "typing began and the delivery died before Herdr confirmed the write, so "
            "whether the text reached the pane is unproven"
        )
    return REACHED_UNPROVEN, (
        "the delivery died in flight with no record of what it typed, so whether the "
        "text reached the pane is unproven"
    )


def _recover_inflight(inflight: str, failed: str, *, max_artifact_bytes: int | None = None) -> list[str]:
    """Never resubmit a prompt whose process died after durable injection intent.

    The filing records whether the text reached the pane, from the dead delivery's
    own stamps (#2874), as every other possibly-submitted filing does. This
    edition has no stranded flush, so a tracked barrier files here where
    Rust repends it; the outcome is the same either way, because the gate
    ranks the filing and the backlog stays held in this very drain.
    """
    recovered: list[str] = []
    for name in sorted(entry for entry in os.listdir(inflight) if entry.endswith(".json")):
        source = os.path.join(inflight, name)
        if _claim_owner_alive(inflight, name):
            # A live claim by a concurrent drain (#1480): leave it for its owner.
            continue
        try:
            document = _load(source, max_artifact_bytes=max_artifact_bytes)
        except AgentDeliveryError:
            document = None
        root = os.path.dirname(inflight)
        if document is None:
            # A lone torn claim keeps its raw quarantine, since its
            # bytes are the record. Beside another copy those bytes
            # can't be judged against it, and filing them over the
            # set would lose whichever prompt wasn't this one.
            others = [path for _phase, path in _queue_copy_paths(root, name[:-5])
                      if path != source]
            if others:
                raise AgentDeliveryError(
                    f"message {name[:-5]} has an unreadable in-flight copy at "
                    f"{source} beside other queue copies ({', '.join(others)}); "
                    "nothing was moved, so inspect the copies and remove the "
                    "one that isn't this prompt")
        else:
            # Every copy, on the claim's original bytes, before any
            # rewrite: stripping the tracking stamps first meant a
            # refusal left an operator who removed the wrong filing
            # with a quarantine where the claim could have settled.
            copies = _queue_copies_for(root, name[:-5], max_artifact_bytes)
            _merge_queue_copies(name[:-5], copies)
            if any(copy.phase == "delivered" for copy in copies):
                # The processed record is the answer, so the claim
                # settles against it rather than filing beside it,
                # and it wasn't recovered or quarantined at all.
                _transition_into_processed(
                    root, source, max_artifact_bytes=max_artifact_bytes)
                _remove_claim_lock(inflight, name)
                continue
        if document is not None:
            verdict, evidence = _recovered_reach(document)
            _record_reach(
                document, verdict, evidence, str(document.get("delivery_pane") or ""),
                typing_began="paste_started_at" in document,
            )
            document["possibly_submitted"] = True
            document["delivery_error"] = (
                "recovered an inflight prompt after process restart; refusing "
                "automatic resubmission"
            )
            document["delivery_failed_at"] = time.time()
            for field in ("paste_tracking", "inflight_from", "paste_started_at",
                          "delivery_claimed_at"):
                document.pop(field, None)
            try:
                _atomic_json(source, document, max_artifact_bytes=max_artifact_bytes)
            except AgentDeliveryError:
                # The quarantine stands on its sidecar alone when the record cannot
                # be rewritten within the artifact bound.
                pass
        # A filing an older queue already holds merges with the claim
        # instead of refusing its destination on every drain.
        destination = _transition_into_failed(
            os.path.dirname(inflight), source, max_artifact_bytes=max_artifact_bytes)
        _failed_metadata(
            destination, outcome="possibly_submitted",
            error="recovered an inflight prompt after process restart; refusing automatic resubmission",
            max_artifact_bytes=max_artifact_bytes,
        )
        _remove_claim_lock(inflight, name)
        recovered.append(name[:-5])
    return recovered


#: ``receipt`` exit statuses (Rust parity).
RECEIPT_IN_TRANSIT = 75
RECEIPT_FAILED = 76
RECEIPT_SET_ASIDE = 65
RECEIPT_UNKNOWN = 1

#: The pending bound when the registry's settings do not set one: 6 hours.
DEFAULT_PENDING_EXPIRY_SECONDS = 6 * 3600.0


def _phase_paths(root: str, message_id: str) -> list[tuple[str, str]]:
    """``(state, path)`` for each phase holding ``message_id``, in state order."""
    filename = f"{message_id}.json"
    found = []
    for state, lane in (
        ("pending", "inbox"), ("pending", "inbox.v2"), ("inflight", "inflight"),
        ("delivered", "processed"), ("failed", "failed"), ("cancelled", "cancelled"),
    ):
        path = os.path.join(root, lane, filename)
        if os.path.isfile(path):
            found.append((state, path))
    return found


def existing_id(
    root: str, message_id: str, *, max_artifact_bytes: int | None = None,
) -> tuple[str, dict[str, object] | None, str] | None:
    """Where an explicit id already stands: ``(state, document, path)`` or ``None``.

    The path travels with the document because an acknowledged barrier
    sits in a dated archive, and the merge travels too because an
    older queue can hold several filing copies whose stamps have to
    decide the recheck together (#2874).
    """
    if _MESSAGE_ID.fullmatch(message_id) is None:
        raise AgentDeliveryError(
            "message id must be 1-255 ASCII letters, digits, dots, underscores, or hyphens "
            "and must start with a letter or digit"
        )
    paths = _queue_copy_paths(root, message_id)
    if not paths:
        return None
    try:
        copies = _queue_copies_for(root, message_id, max_artifact_bytes)
    except _CopyIdMismatch:
        raise
    except AgentDeliveryError:
        # A lone torn archive stays forensic; a duplicate refuses.
        if len(paths) == 1 and _is_archive_copy(paths[0][1]):
            return None
        raise
    if all(_is_archive_copy(copy.path) for copy in copies):
        # An acknowledged barrier still holds its queue, so a same-id
        # resend answers that filing rather than queue a second
        # teaching. Ordinary archives alone stay acknowledged,
        # whatever stamps they carry, and several barrier archives
        # answer as the one filing they are.
        if any(_barrier_rank(copy.document, message_id) is not None for copy in copies):
            return "failed", _merge_queue_copies(message_id, copies), copies[0].path
        return None
    # Every copy decides together, in the shared precedence: taking
    # the first phase let a pending copy outrank the filing beside it,
    # so the resend drained work the filing said may already be typed.
    _merge_queue_copies(message_id, copies)
    return _copies_state(message_id, copies)


def id_still_queued(root: str, message_id: str) -> bool:
    """Whether ``message_id`` is still queued for a later drain, from the queue itself."""
    if not message_id:
        return False
    return any(state in ("pending", "inflight") for state, _ in _phase_paths(root, message_id))


def header_sender(text: str) -> str | None:
    """The sender a prompt's own text names, when its header names one.

    A caller that puts framing above a brief reads this from the
    pristine brief and stamps it explicitly, because the
    hand-written header no longer stands on the first line.
    """
    from agentctl import sender_header

    lines = text.splitlines()
    if lines:
        header = sender_header.parse(lines[0].strip())
        if header is not None and header.sender.strip():
            return header.sender
    return None


def _stamped_sender(text: str) -> str | None:
    """The sender to stamp at enqueue: the prompt's sender header, else $AGENTCTL_AGENT."""
    header = header_sender(text)
    if header is not None:
        return header
    env = os.environ.get("AGENTCTL_AGENT", "")
    if env and env.strip() == env and not any(c.isspace() for c in env) and "/" not in env and "\\" not in env:
        return env
    return None


def _sender_of(document: dict[str, object]) -> str:
    """Who sent a queued prompt: its stamp, its sender fields, or its header."""
    for key in ("sender_agent", "sender", "from"):
        value = document.get(key)
        if isinstance(value, str) and value.strip():
            return value
    text = document.get("text")
    if isinstance(text, str) and text:
        from agentctl import sender_header

        header = sender_header.parse(text.splitlines()[0])
        if header is not None:
            return header.sender
    return "unknown"


_SCREEN_TAKEN_SUFFIX = " shows the prompt above its composer, taken"


def _recorded_proof_kind(proof: str) -> str:
    """What kind of proof a ``transcript_proof`` string is (#3160).

    The screen-region proof rides in that field for older readers, but it
    is a look at the pane, not at the harness's own transcript.
    """
    return "screen" if proof.endswith(_SCREEN_TAKEN_SUFFIX) else "harness_transcript"


def _record_delivery_proof(
    document: dict[str, object], verified: bool, evidence: str | None = None,
) -> None:
    """Record what proved a delivery being filed processed (#3160).

    The kinds match the other edition's: ``harness_transcript`` when the
    harness's own record names the prompt, ``native_goal`` when Codex already held the exact registered goal and
    nothing was typed (#3180), ``screen`` when the composer
    was checked and the prompt left it, and ``lifecycle`` when the pane
    only reported working. This edition has no harness-transcript
    adapter, so its own drains record the last two; a record another
    drainer proved keeps its kind. A missing transcript proof never
    downgrades the delivery, because a prompt queued behind a running
    turn and a transcript that has not flushed yet look exactly like a
    lost one, so absence is unproven rather than non-arrival.
    """
    proof = document.get("transcript_proof")
    if isinstance(proof, str) and proof:
        kind, shown = _recorded_proof_kind(proof), proof
    elif verified and evidence is not None and evidence.startswith("goal unchanged (native "):
        # Codex already held the exact registered goal, so nothing was
        # typed (#3180): the harness's own goal state proved it, which
        # is neither a screen look nor a transcript entry.
        kind, shown = "native_goal", evidence
    elif verified:
        kind = "screen"
        shown = evidence or "a screen-proving working wait saw the prompt taken"
    else:
        kind = "lifecycle"
        shown = (
            "the pane reported working after an unconfirmed submission; "
            "no screen or harness-transcript proof names the prompt"
        )
    document["delivery_proof"] = kind
    document["delivery_evidence"] = shown


def _delivery_proof_kind(document: dict[str, object]) -> str | None:
    """The proof kind a processed record carries, for its receipt (#3160)."""
    recorded = document.get("delivery_proof")
    if recorded in ("harness_transcript", "native_goal", "screen", "lifecycle"):
        return str(recorded)
    proof = document.get("transcript_proof")
    if isinstance(proof, str) and proof:
        return _recorded_proof_kind(proof)
    label = document.get("paste_label")
    if document.get("verified_submission") is True or (isinstance(label, str) and label):
        return "screen"
    if "confirmed_at" in document and "delivery_pane" in document:
        return "lifecycle"
    return None


def _failed_resend(
    root: str, message_id: str, advice: str, max_artifact_bytes: int | None,
    context: str = "pane",
) -> str:
    if any(barrier.id == message_id
           for barrier in _holding_failed_barriers(root, max_artifact_bytes)):
        if context == "journal":
            return (f"{advice}; this barrier keeps holding its queue until an "
                    "operator answers it; the Rust cancel verb always releases it "
                    "and works beside the journal, though an operation that's "
                    "actually running may defer it, and a same-id resend rechecks "
                    "arrival only once the journal completes")
        return (f"{advice}; this barrier keeps holding its queue until an operator "
                "answers it; the Rust cancel verb always releases it, and a same-id "
                "resend rechecks arrival")
    return advice


def receipt_document(
    root: str, message_id: str, *, pending_expiry_seconds: float = DEFAULT_PENDING_EXPIRY_SECONDS,
    max_artifact_bytes: int | None = None, context: str = "pane",
) -> tuple[dict[str, object], int]:
    """Where ``message_id`` ended in the queue at ``root``, as one definite state (#2874).

    Answers the shared receipt document and exit statuses, for
    ``agentctl adv delivery receipt NAME ID`` and for
    ``agentctl status NAME --message ID``. ``context`` is which queue
    this is — ``pane``, ``journal`` or ``archived`` — since the escape
    the words may promise depends on it.
    """
    document, code, _needs = _receipt_document(
        root, message_id, pending_expiry_seconds=pending_expiry_seconds,
        max_artifact_bytes=max_artifact_bytes, context=context)
    return document, code


def _receipt_document(
    root: str, message_id: str, *, pending_expiry_seconds: float = DEFAULT_PENDING_EXPIRY_SECONDS,
    max_artifact_bytes: int | None = None, context: str = "pane",
) -> tuple[dict[str, object], int, str | None]:
    """``receipt_document``, with what a delivery order holding the
    prompt needs beside it. The classification stays out of the JSON:
    the managed receipt spends it on its journal sentence and drops it,
    rather than re-reading a queue that may have moved."""
    if not _queue_copy_paths(root, message_id):
        return (
            {
                "message_id": message_id, "state": "unknown",
                "resend": "unknown: this queue holds no prompt with this id",
            },
            RECEIPT_UNKNOWN, None,
        )
    # The resend's precedence, over every copy judged whole, except
    # that archives alone are the acknowledged failure a receipt
    # exists to name. The decisive-filing rule does the rest: a safe
    # archive beside pending work reads pending, because the next
    # drain types it, while an unsafe one reads failed, because no
    # drain will. The record is the state's canonical copy, and a
    # failed or pending answer merges its copies as the recheck does.
    copies = _queue_copies_for(root, message_id, max_artifact_bytes)
    _merge_queue_copies(message_id, copies)
    found = _copies_state(message_id, copies, archives_alone_failed=True)
    assert found is not None
    state, document, path = found
    acknowledged = (state == "failed" and not any(
        copy.phase == "failed" and not _is_archive_copy(copy.path) for copy in copies))
    receipt: dict[str, object] = {
        "message_id": message_id,
        "sender": _sender_of(document),
        "pane": document.get("delivery_pane"),
        "record": path,
        "recipient_agent": document.get("recipient_agent"),
        "recipient_token": document.get("recipient_token"),
    }
    # A deadline is whole milliseconds or it isn't one, as in Rust: a
    # hand-written float mustn't become a promise only this edition keeps.
    raw_not_after = document.get("not_after")
    not_after = (raw_not_after if type(raw_not_after) is int and raw_not_after >= 0
                 else None)
    queued_at = document.get("queued_at")
    deadline: float | None = None
    if not_after is not None:
        deadline = not_after / 1000.0
    elif isinstance(queued_at, (int, float)) and not isinstance(queued_at, bool):
        deadline = float(queued_at) + pending_expiry_seconds
    if state == "pending":
        # A gated prompt is held, not pending: the next drain won't
        # type it until its barrier or dependency settles, and the
        # receipt names which, in words this queue can keep. The
        # managed receipt puts a journal in front of this one.
        found_gate = _delivery_order_hold(
            root, message_id, document, max_artifact_bytes, context)
        gate, needs = found_gate if found_gate is not None else (None, None)
        receipt.update({
            "state": "held" if gate is not None else "pending",
            "reason": gate if gate is not None else document.get("delivery_error"),
            "blocked_reason": document.get("blocked_reason"),
            "blocked_passes": document.get("blocked_passes"),
            "queued_at": queued_at,
            # The pending bound never ends an ordering item or work a
            # barrier holds or has held, so neither has a deadline to
            # promise except a valid not_after on ordinary held work.
            # Writers can't set one on an ordering item, so that shape
            # there is a hand edit.
            "deadline": (not_after / 1000.0 if not_after is not None else None)
            if DELIVERY_ORDER in document or gate is not None
            or _barrier_has_held(root, document, max_artifact_bytes) else deadline,
            "resend": ("no: it is held untyped by a delivery order, and a drain types "
                       "it when that order allows; the reason names what has to "
                       "change first" if gate is not None
                       else "no: it is still queued and the next drain types it"),
        })
        return receipt, RECEIPT_IN_TRANSIT, needs
    if state == "inflight":
        receipt.update({
            "state": "inflight", "queued_at": queued_at,
            # An exemption doesn't end when a drain claims the item:
            # an in-flight barrier, and ordinary work a barrier has
            # held, carry no bound the pending receipt wouldn't have
            # promised them either.
            "deadline": (not_after / 1000.0 if not_after is not None else None)
            if DELIVERY_ORDER in document
            or _barrier_has_held(root, document, max_artifact_bytes) else deadline,
            "resend": "no: a drain is typing it now",
        })
        return receipt, RECEIPT_IN_TRANSIT, None
    if state == "delivered":
        # What proved it, and how strongly (#3160): only
        # harness_transcript says the harness's own record names the
        # prompt, and the receipt says so out loud rather than letting
        # delivered claim more than the drain saw.
        proof_kind = _delivery_proof_kind(document)
        receipt.update({
            "state": "delivered", "delivery_state": document.get("delivery_state"),
            "confirmed_at": document.get("confirmed_at"),
            "proof": proof_kind,
            "evidence": document.get("delivery_evidence") or document.get("transcript_proof"),
            "transcript": "proved" if proof_kind == "harness_transcript" else "unproven",
            "reclassified_at": document.get("reclassified_at"),
            "resend": (
                "no: it was delivered, and the harness transcript names the prompt"
                if proof_kind == "harness_transcript"
                else "no: Codex already held this exact goal, so the drain typed nothing"
                if proof_kind == "native_goal"
                else "no blind retype: it was delivered on the proof above, but no harness "
                "transcript proof names the prompt, so transcript presence is unproven "
                "rather than disproved; read the agent's transcript before sending it "
                "again under a new id"
                if proof_kind is not None
                else "no blind retype: an older drainer filed it delivered without recording "
                "what proved it; read the agent's transcript before sending it again "
                "under a new id"
            ),
        })
        return receipt, 0, None
    if state == "failed":
        verdict = reached_target_of(document)
        answers = {REACHED_PROVEN: "yes", REACHED_PROVEN_NOT: "no", REACHED_UNPROVEN: "unproven"}
        # Beside a journal a same-id resend still loads first and
        # refuses, so the recheck waits for the rerun even where the
        # Rust cancel doesn't. An archived copy gets its own words
        # from the managed receipt, which is why only the journal
        # differs here.
        journal = context == "journal"
        resends = {
            REACHED_PROVEN: "no: it reached the target pane, so sending it again would duplicate it",
            REACHED_PROVEN_NOT: (
                "yes, once the journal completes: it never reached the target "
                "pane; send it again under this same id" if journal else
                "yes: it never reached the target pane; send it again under this same id"),
            REACHED_UNPROVEN: (
                "not yet: whether it reached the target pane is unproven; once the "
                "journal completes, send it again under this same id, which "
                "rechecks arrival before requeueing, never under a new id"
                if journal else
                "not yet: whether it reached the target pane is unproven; send it again "
                "under this same id, which rechecks arrival before requeueing, never under "
                "a new id"
            ),
        }
        bare = (
            "not yet: this filing records no reach verdict; once the journal "
            "completes, send it again under this same id, which rechecks "
            "arrival before requeueing, never under a new id" if journal else
            "not yet: this filing records no reach verdict; send it again under this "
            "same id, which rechecks arrival before requeueing, never under a new id")
        receipt.update({
            "state": "failed", "acknowledged": acknowledged,
            "reason": document.get("delivery_error"),
            "probable_misroute": document.get("probable_misroute") is True,
            "reached_pane": answers.get(verdict or "", "not recorded"),
            "reached_target": verdict,
            "reached_other": document.get("reached_other"),
            "reached_pane_evidence": document.get("reached_pane_evidence"),
            "resend": _failed_resend(root, message_id, (
                # The recheck can still prove arrival here, but never
                # non-arrival, so don't invite a requeue that won't happen.
                # Beside a journal it waits for the rerun, as the
                # ordinary sentences do.
                ("not yet: this filing reached the delivery-attempt bound, so once the "
                 "journal completes, a same-id resend can only reclassify it delivered "
                 "on transcript proof, never requeue it, and never send it under a "
                 "new id" if journal else
                 "not yet: this filing reached the delivery-attempt bound, so a same-id "
                 "resend can only reclassify it delivered on transcript proof, never "
                 "requeue it, and never send it under a new id")
                if _attempt_bound_filing(document) and verdict != REACHED_PROVEN
                else resends.get(verdict or "", bare)),
                                     max_artifact_bytes, context),
        })
        return receipt, RECEIPT_FAILED, None
    receipt.update({
        "state": "cancelled", "reason": document.get("cancel_reason"),
        "detail": document.get("cancel_detail"),
        "resend": (
            "yes, if still wanted: its time bound passed and it was never typed"
            if document.get("cancel_reason") == "expired"
            else "only if still wanted: it was set aside untyped"
        ),
    })
    return receipt, RECEIPT_SET_ASIDE, None


def requeue_failed_id(
    root: str, message_id: str, filing: str, *, max_artifact_bytes: int | None = None,
) -> None:
    """Move a failed filing back to a pending lane under its same id (#2874).

    Only a same-id resend whose recheck proved non-arrival calls this. The caller
    holds the queue's delivery lock (the send paths serialize explicit ids).
    """
    # The caller names the filing it rechecked, archive included,
    # and every filing copy settles with it. Proven non-arrival is
    # also what heals a pending duplicate a drain had to hold beside
    # the filing, so those copies merge in rather than refusing the
    # one remedy the hold named. A claim, a processed record or a
    # cancelled copy still refuses by name, because each contradicts
    # the proven non-arrival in its own way.
    _record_delivery_order_holds(root, max_artifact_bytes)
    copies = _queue_copies_for(root, message_id, max_artifact_bytes)
    _merge_queue_copies(message_id, copies)
    filings = [copy for copy in copies if copy.phase == "failed"]
    pending = [copy for copy in copies if copy.phase == "pending"]
    other = [copy for copy in copies if copy.phase not in ("failed", "pending")]
    if other:
        raise AgentDeliveryError(
            f"message {message_id} also stands outside its failed filings "
            f"({', '.join(copy.path for copy in other)}), so it will not be "
            "requeued until those copies are settled; nothing was moved, so "
            "inspect the copies and remove the stale one before resending "
            "under the same id")
    if not any(copy.path == filing for copy in filings):
        raise AgentDeliveryError(
            f"message {message_id} has no failed filing at {filing}, so nothing "
            "was requeued")
    failed_path = filings[0].path
    document = _merge_queue_copies(message_id, [*filings, *pending])
    if "raw_slash" in document:
        # #2838, defence in depth beside arrival_recheck: stripping a typed
        # filing's stamps here would hand a later Rust drain a command to
        # type again, so this edition requeues no raw_slash at all.
        raise AgentDeliveryError(
            f"message {message_id} is a raw_slash command only the Rust edition "
            "may recheck or requeue; its failed filing stands"
        )
    # Defence in depth beside the recheck: an attempt-bound filing
    # never qualifies, whatever verdict a caller brought.
    if _attempt_bound_filing(document):
        raise AgentDeliveryError(
            f"message {message_id} reached the delivery-attempt bound, so it will not "
            "be requeued: earlier attempts may have typed, and its failed filing stands"
        )
    for field in (
        "possibly_submitted", "delivery_error", "delivery_failed_at", "probable_misroute",
        "recipient_changed",
        "reached_target", "reached_pane", "reached_pane_evidence", "reached_other",
        "reached_legacy",
        "misroutes", "typing_began", "paste_written_at", "key_sent_at", "prompt_written_at",
        "blocked_reason", "blocked_passes", "blocked_screen", "delivery_blocked_at",
        "stranded_at", "stranded_passes", "paste_label", "verified_submission",
        "transcript_proof", "delivery_proof", "delivery_evidence", "typed_as", "inflight_at",
        "transcript_baseline", DELIVERY_ORDER_RELEASED_AT, DELIVERY_ORDER_RELEASE_REASON,
    ):
        document.pop(field, None)
    # A requeue is the operator's later word, so a tombstone a contended
    # cancel left standing must not set the item aside at the next drain.
    try:
        os.unlink(os.path.join(root, "cancel", f"{message_id}.json"))
    except OSError:
        pass
    document["delivery_attempts"] = 0
    document["tui_delivery_attempts"] = 0
    document["delivery_state"] = "pending"
    document["requeued_at"] = time.time()
    requeues = document.get("requeues")
    document["requeues"] = (int(requeues) if isinstance(requeues, int) else 0) + 1
    lane = ("inbox.v2" if any(key in document
                              for key in ("not_after", "supersede_key"))
            else "inbox")
    destination = os.path.join(root, lane, f"{message_id}.json")
    os.makedirs(os.path.dirname(destination), mode=0o700, exist_ok=True)
    _atomic_json(failed_path, document, max_artifact_bytes=max_artifact_bytes)
    # The cleaned record is durable on the canonical copy before the
    # duplicates go, so a crash here leaves a set a rerun can finish.
    for copy in [*filings[1:], *pending]:
        _remove_queue_copy(copy.path)
    _transition(failed_path, destination, max_artifact_bytes=max_artifact_bytes)
    try:
        os.unlink(failed_path + ".error")
    except OSError:
        pass


def reclassify_failed_delivered(
    root: str, message_id: str, filing: str, proof: str, pane: str, *,
    max_artifact_bytes: int | None = None,
) -> bool:
    """Reclassify a failed filing as delivered on transcript proof (#2875)."""
    if not os.path.isfile(filing):
        return False
    # The work the filing held takes its exemption first, since proof
    # can release a queue without any drain running. Every copy is
    # then judged before anything is rewritten: the old scan rewrote
    # an archive as queued, dropped its possibly-submitted flag, and
    # swallowed the duplicate transition's failure, so no later scan
    # would even try it.
    _record_delivery_order_holds(root, max_artifact_bytes)
    copies = _queue_copies_for(root, message_id, max_artifact_bytes)
    filings = [copy for copy in copies if copy.phase == "failed"]
    if not any(copy.path == filing for copy in filings):
        return False
    _merge_queue_copies(message_id, copies)
    if any(copy.phase == "delivered" for copy in copies):
        # The processed record is the proof, and the filings beside
        # it are stale.
        return _settle_processed_copies(root, message_id, max_artifact_bytes)
    inflight = next((copy for copy in copies if copy.phase == "inflight"), None)
    if inflight is not None:
        raise AgentDeliveryError(
            f"message {message_id} also stands in flight at {inflight.path}, so "
            "transcript proof can't settle its filings yet; nothing was moved")
    failed_path = filings[0].path
    document = _merge_queue_copies(message_id, filings)
    if "raw_slash" in document:
        return False  # #2838: an echo never reclassifies a bare slash command
    document["transcript_proof"] = proof
    document["verified_submission"] = True
    _record_delivery_proof(document, True)
    document["delivery_state"] = "queued"
    document["confirmed_at"] = time.time()
    document["reclassified_at"] = time.time()
    document.pop("possibly_submitted", None)
    document.pop("probable_misroute", None)
    document.pop("recipient_changed", None)
    _record_reach(document, REACHED_PROVEN, proof, pane)
    _atomic_json(failed_path, document, max_artifact_bytes=max_artifact_bytes)
    # The other filings, a pending duplicate and a cancelled copy go
    # with the move, so proof can't leave a barrier holding beside
    # the processed record it just made.
    _transition_into_processed(root, failed_path, max_artifact_bytes=max_artifact_bytes)
    return True


def _has_reclassification_work(root: str, max_artifact_bytes: int | None) -> bool:
    """Whether ``reclassify_unproven`` could act on anything standing here.

    The candidates are the ones that scan reads: the failed lane plus
    the holding barriers an archive may have taken out of it. A
    possibly-submitted filing may earn transcript proof, and any
    identifier standing in more than one copy may need the processed
    record's settlement or the duplicates' refusal, torn and
    disagreeing copies included, while a readable candidate naming
    a different id than its file earns the scan's refusal by name
    whatever else stands. A lone filing that wasn't possibly
    submitted, under its own name or none, is the one candidate
    reclassification always passes over, malformed filings
    included: one bad file that listdir happens to return first
    must not hide the work beside it (#3412).
    """
    failed = os.path.join(root, "failed")
    paths = [os.path.join(failed, name) for name in sorted(os.listdir(failed))
             if name.endswith(".json")] if os.path.isdir(failed) else []
    barriers = _holding_failed_barriers(root, max_artifact_bytes)
    if any(barrier.document.get("possibly_submitted") is True
           or barrier.document.get("id") not in (None, barrier.id)
           for barrier in barriers):
        return True
    for path in paths:
        try:
            filing = _load(path, max_artifact_bytes=max_artifact_bytes)
        except (AgentDeliveryError, OSError):
            continue
        if (filing.get("possibly_submitted") is True
                or filing.get("id") not in (None, os.path.basename(path)[:-5])):
            return True
    paths += [barrier.path for barrier in barriers if barrier.path not in paths]
    identifiers: list[str] = []
    for path in paths:
        identifier = os.path.basename(path)[:-5]
        if identifier not in identifiers:
            identifiers.append(identifier)
    directories = [os.path.join(root, lane) for lane in (
        "inbox", "inbox.v2", "inflight", "processed", "failed", "cancelled")]
    directories += _failed_directories(root)[1:]
    return any(
        sum(os.path.lexists(os.path.join(directory, f"{identifier}.json"))
            for directory in directories) > 1
        for identifier in identifiers)


def reclassify_unproven(
    client: HerdrClient, info: AgentPaneInfo, root: str, *,
    max_artifact_bytes: int | None = None,
) -> list[str]:
    """Reclassify filings the target's transcript region now proves delivered (#2875).

    A filing that can't be read or proved stays filed, and one beside
    a live claim waits for its drain. A settlement that starts and
    then fails raises instead, because the copies were judged whole
    before anything moved.
    """
    reclassified: list[str] = []
    failed = os.path.join(root, "failed")
    paths = [os.path.join(failed, name) for name in sorted(os.listdir(failed))
             if name.endswith(".json")] if os.path.isdir(failed) else []
    # An acknowledged barrier keeps holding, so proof it arrived must
    # still be able to release it; ordinary archives stay acknowledged.
    paths += [barrier.path for barrier in _holding_failed_barriers(root, max_artifact_bytes)
              if barrier.path not in paths]
    identifiers: list[str] = []
    for path in paths:
        identifier = os.path.basename(path)[:-5]
        if identifier not in identifiers:
            identifiers.append(identifier)
    for identifier in identifiers:
        try:
            copies = _queue_copies_for(root, identifier, max_artifact_bytes)
        except _CopyIdMismatch:
            raise
        except AgentDeliveryError:
            # A lone torn filing stays filed. An unreadable duplicate
            # beside a readable one refuses by name instead, because
            # proof mustn't outrun it.
            standing = sum(
                os.path.lexists(os.path.join(directory, f"{identifier}.json"))
                for directory in (
                    os.path.join(root, lane) for lane in (
                        "inbox", "inbox.v2", "inflight", "processed", "failed",
                        "cancelled")))
            standing += sum(
                os.path.lexists(os.path.join(directory, f"{identifier}.json"))
                for directory in _failed_directories(root)[1:])
            if standing > 1:
                raise
            continue
        if any(copy.phase == "inflight" for copy in copies):
            continue
        filings = [copy for copy in copies if copy.phase == "failed"]
        if not filings:
            continue
        if any(copy.phase == "delivered" for copy in copies):
            if reclassify_failed_delivered(
                    root, identifier, filings[0].path,
                    "the processed record already proves delivery", info.pane_id,
                    max_artifact_bytes=max_artifact_bytes):
                reclassified.append(identifier)
            continue
        document = _merge_queue_copies(identifier, filings)
        if document.get("possibly_submitted") is not True:
            continue
        try:
            proof, _verdict, _evidence = arrival_recheck(client, info, document)
        except Exception:
            # A proof read that fails leaves the filing unproven (#2874);
            # it never aborts the drain that asked.
            continue
        if proof and reclassify_failed_delivered(
            root, identifier, filings[0].path, proof, info.pane_id,
            max_artifact_bytes=max_artifact_bytes,
        ):
            reclassified.append(identifier)
    return reclassified

#: Consecutive drain passes recording the same permanent blocked class with the
#: screen settled between passes after which the prompt is filed failed (#2874).
BLOCKED_PASS_BOUND = 3

_PERMANENT_BLOCKED = frozenset({
    "recipient_refused", "pane_missing", "binding_mismatch", "foreign_draft", "dialog_open",
})


#: A slash or goal item a working pane holds for an idle one (#3180
#: codex-goal-pending-retype). The drain records it, ordinary prompts
#: behind it pass it, and status and the watcher name it by this kind.
HEAD_OF_LINE_SLASH_HELD = "head_of_line_slash_held"


def _slash_command(document: dict[str, object]) -> str | None:
    """The command word of an idle-gated slash item, or ``None``.

    The gate is the readiness one: stored text opening with ``/``. Only
    the first word ever leaves the queue document, so a goal's objective
    doesn't ride into status or a watcher notice.
    """
    text = document.get("text")
    if not isinstance(text, str) or not text.lstrip().startswith("/"):
        return None
    return text.lstrip().split()[0][:64]


def classify_blocked(detail: str) -> str:
    """The closed blocked-reason class a drain detail names (#2874)."""
    lower = detail.lower()
    if "composer_unreadable:" in lower or "composer is unreadable" in lower:
        return "composer_unreadable"
    if "input_stalled:" in lower or "late_paste" in lower or "stranded_prompt" in lower:
        return "input_stalled"
    if ("composer already holds unsubmitted text" in lower
            or "composer is occupied by an unattributed draft" in lower
            or "refusing to append" in lower):
        return "foreign_draft"
    if any(marker in lower for marker in (
            "pane_not_found", "workspace_not_found", "tab_not_found", "pane-missing",
            "no such pane")):
        return "pane_missing"
    if any(marker in lower for marker in (
            "target moved from locked pane", "queue is bound", "binding mismatch",
            "does not match the queue")):
        return "binding_mismatch"
    if any(marker in lower for marker in (
            "refusing input", "recipient", "workspace is", "cwd is")):
        return "recipient_refused"
    if "is blocked" in lower or "dialog or menu may be open" in lower:
        return "dialog_open"
    if any(marker in lower for marker in (
            "did not become idle/done within", "stayed held for the drain",
            "deadline passed", "cancelled before", "waits for the agent",
            "did not accept the prompt", "burst pacing", "admission hold bound",
            "composer read failed", "no composer model", HEAD_OF_LINE_SLASH_HELD)):
        return "busy"
    return "other"


def pending_retryable(detail: str) -> bool:
    """Whether a blocked detail names a readiness wait rather than an ending.

    Only two details count: a pane that didn't become idle or done within
    its budget, and work that stayed held for the drain. Anything else
    ends the wait instead of earning another probe.
    """
    return "did not become idle/done within" in detail or "stayed held for the drain" in detail


def readiness_signature(
    client: HerdrClient, target: Target, *, deliver_while_working: bool = False,
) -> tuple[str, bool]:
    """One lock-free readiness look for a managed probe loop.

    The pair is a coarse signature of what readiness depends on, plus
    whether the pane looks ready enough for a locked attempt now. This
    edition's classifier doesn't call a working Muse pane typeable
    without ``deliver_while_working``, and the gate keeps that judgment
    exactly: working signatures carry the composer class, never the
    screen text a running turn redraws constantly, and a blocked pane
    carries a screen hash, because each distinct dialog earns an attempt.
    Staged and unknown panes carry only their status. They aren't ready,
    and the loop clears its signature memory on every not-ready look, so a
    hash there would cost a screen read at poll frequency and then be
    thrown away; housekeeping bounds what only a locked attempt can see
    on such a pane. The gate types nothing and proves nothing; the locked
    attempt rechecks the recipient and screen before claiming.
    """
    try:
        info = resolve_target(client, target)
    except Exception as exc:
        return f"error:{exc}", False
    from agentctl.harness_tui import State, harness_tui

    def screen() -> str:
        return client.read(info.pane_id, source="visible", lines=200)

    def hashed(status: str, ready: bool) -> tuple[str, bool]:
        try:
            return (f"{status}:{hashlib.sha256(screen().encode()).hexdigest()}", ready)
        except Exception as exc:
            return f"{status}:read-error:{exc}", ready

    if info.status in ("idle", "done"):
        return info.status, True
    if info.status == "working":
        adapter = harness_tui(info.agent)
        if adapter is None or not adapter.working_followups:
            return "working:unsupported", False
        if info.agent == "claude" and deliver_while_working:
            return "working:claude", True
        try:
            state = adapter.classify(screen()).state
        except Exception as exc:
            return f"working:read-error:{exc}", False
        if state == State.QUESTION:
            return "working:decision", True
        typeable = state in (State.WORKING, State.IDLE) and (
            deliver_while_working or info.agent == "codex")
        return f"working:{state}", typeable
    if info.status == "unknown" and info.agent == "codex":
        codex_ready = getattr(client, "codex_idle_ready", None)
        try:
            if callable(codex_ready) and codex_ready(info):
                return "unknown:codex-idle", True
        except Exception:
            pass
        return "unknown", False
    if info.status == "blocked":
        return hashed("blocked", True)
    return info.status, False


def _settled_screen_hash(client: HerdrClient, pane: str, detail: str = "") -> str | None:
    """A hash of the target's visible screen, ``"pane-missing"``, or ``None`` (#2874).

    Only a permanent block counts settled passes, so a busy pane isn't
    read again under the locks for a hash ``_note_blocked`` discards.
    """
    if detail and classify_blocked(detail) not in _PERMANENT_BLOCKED:
        return None
    try:
        screen = _read_visible_screen(client, pane)
    except Exception as exc:
        detail = str(exc).lower()
        if any(marker in detail for marker in (
                "pane_not_found", "workspace_not_found", "tab_not_found")):
            return "pane-missing"
        return None
    return hashlib.sha256(screen.encode("utf-8")).hexdigest()


def _note_blocked(document: dict[str, object], detail: str, screen_hash: str | None) -> bool:
    """Record one blocked pass; ``True`` when the permanent bound files it (#2874)."""
    reason = classify_blocked(detail)
    previous_reason = document.get("blocked_reason")
    previous_passes = document.get("blocked_passes")
    previous_screen = document.get("blocked_screen")
    document["blocked_reason"] = reason
    if DELIVERY_ORDER in document:
        # Blocked passes never file an ordering item. The block is a
        # state of the pane, not of the teaching, and filing it would
        # release everything behind it untaught if the gate didn't rank
        # the filing, and a pane's state is no reason to end a teaching.
        document.pop("blocked_passes", None)
        document.pop("blocked_screen", None)
        return False
    if reason not in _PERMANENT_BLOCKED:
        document.pop("blocked_passes", None)
        document.pop("blocked_screen", None)
        return False
    if screen_hash is None:
        return False
    passes = (
        int(previous_passes) + 1
        if previous_reason == reason and previous_screen == screen_hash
        and isinstance(previous_passes, int) and previous_passes > 0
        else 1
    )
    document["blocked_passes"] = passes
    document["blocked_screen"] = screen_hash
    return passes >= BLOCKED_PASS_BOUND


def _file_blocked(
    root: str, path: str, document: dict[str, object], detail: str, pane: str,
    attempts: int, *, max_artifact_bytes: int | None,
) -> None:
    """File a permanently blocked prompt failed: never typed, followers proceed (#2874)."""
    reason = classify_blocked(detail)
    filed_detail = (
        f"blocked_{reason}: {detail}; filed after {BLOCKED_PASS_BOUND} consecutive drain "
        "passes recording the same permanent block with the screen settled between them; "
        "never typed"
    )
    document["delivery_attempts"] = attempts + 1
    document["tui_delivery_attempts"] = attempts + 1
    document["delivery_error"] = _bounded_error(filed_detail, max_artifact_bytes)
    document["delivery_failed_at"] = time.time()
    document.pop("possibly_submitted", None)
    _record_reach(
        document, REACHED_PROVEN_NOT,
        f"nothing was typed into pane {pane}: the prompt was blocked ({reason}) on every pass",
        pane,
    )
    for field in ("paste_tracking", "inflight_from", "paste_started_at",
                  "delivery_claimed_at", "inflight_at"):
        document.pop(field, None)
    _atomic_json(path, document, max_artifact_bytes=max_artifact_bytes)
    failed_path = _transition_into_failed(
        root, path, max_artifact_bytes=max_artifact_bytes)
    _failed_metadata(
        failed_path, outcome="possibly_submitted", error=filed_detail,
        max_artifact_bytes=max_artifact_bytes,
    )


def _ever_typed(document: dict[str, object]) -> bool:
    """Whether typing may ever have reached this pending item, as in Rust.

    The one typing-evidence reading, flag included, because the
    pending bound's detail promises the prompt was never typed and a
    narrower list here made that promise about copies carrying a
    paste write, a sent key or the ``possibly_submitted`` flag alone.
    """
    return _typing_may_have_reached(document)


def expire_pending(
    root: str, bound_seconds: float, now_seconds: float, *,
    max_artifact_bytes: int | None = None,
) -> list[str]:
    """Set aside never-typed prompts past the pending bound (#2874), as ``expired``.

    The caller holds the queue's delivery lock. Returns the identifiers set aside.
    """
    return _expire_pending(
        root, bound_seconds, now_seconds, max_artifact_bytes=max_artifact_bytes)[0]


def _expire_pending(
    root: str, bound_seconds: float, now_seconds: float, *,
    max_artifact_bytes: int | None = None,
) -> tuple[list[str], list[str]]:
    """``expire_pending``, with the duplicates a processed record settled.

    An aged pending copy of work that's already typed or filed must
    never be relabelled expired, so each identifier is judged whole
    once: a processed record settles it for the drain to count
    delivered, a hold, a retirement or an error skips it for the
    claim to name, and only a clear canonical copy faces the bound.
    """
    _record_delivery_order_holds(root, max_artifact_bytes)
    expired: list[str] = []
    settled_ids: list[str] = []
    settled: float | None = None
    settled_read = False
    cancelled = os.path.join(root, "cancelled")
    identifiers: list[str] = []
    for lane in ("inbox", "inbox.v2"):
        lane_path = os.path.join(root, lane)
        if not os.path.isdir(lane_path):
            continue
        for name in sorted(entry for entry in os.listdir(lane_path) if entry.endswith(".json")):
            if name[:-5] not in identifiers:
                identifiers.append(name[:-5])
    for identifier in identifiers:
        name = f"{identifier}.json"
        if _has_duplicate_copies(root, identifier):
            try:
                judgment = _judge_pending_copies(
                    root, identifier, max_artifact_bytes, canonicalize=True)
            except AgentDeliveryError:
                continue
            if judgment.kind == "settled":
                settled_ids.append(identifier)
                continue
            if judgment.kind != "clear" or judgment.document is None:
                continue
            path, document = judgment.path, judgment.document
        else:
            path = next(path for _phase, path in _queue_copy_paths(root, identifier))
            try:
                document = _load(path, max_artifact_bytes=max_artifact_bytes)
            except AgentDeliveryError:
                continue
        if _ever_typed(document):
            continue
        # The one set-aside reading, as Rust's expiry asks it: a
        # clean copy this pass reaches ends here, count unparsed,
        # where typing evidence above or a drain without this pass
        # leaves the same deadline to the count parse at its turn.
        aside = _set_aside_reason(root, name, document, int(now_seconds * 1000))
        detail = aside[1] if aside is not None and aside[0] == "expired" else None
        queued_at = document.get("queued_at")
        # The pending bound never ends an ordering item, or work a
        # barrier holds or has held: a paused or long-blocked lane
        # would otherwise lose its teaching after the bound and then
        # drain its queue untaught, and a failed barrier can hold
        # carried work for as long as an operator takes to answer it.
        # The held stamp survives the barrier, so cancelling it can't
        # expire the work it was meant to release. An item's own
        # not_after above still ends it, because that deadline was its
        # writer's explicit word.
        if (detail is None and DELIVERY_ORDER not in document
                and not _delivery_order_held(document)
                and _delivery_order_gate(
                    root, name[:-5], document, max_artifact_bytes).kind != "held"
                and isinstance(queued_at, (int, float))
                and not isinstance(queued_at, bool)):
            waited = now_seconds - float(queued_at)
            if waited >= bound_seconds:
                detail = (
                    f"pending_expiry: queued {waited:.0f} s before, past the registry's "
                    f"pending_expiry_seconds of {bound_seconds:.0f}; never typed"
                )
        if detail is None:
            continue
        if detail.startswith("pending_expiry:"):
            # A barrier that settled under a build that wrote no held
            # stamp still held this work, and its artifact says when.
            if not settled_read:
                settled = _latest_settled_barrier(root, max_artifact_bytes)
                settled_read = True
            if _settled_barrier_held(document, settled):
                document[DELIVERY_ORDER_HELD_AT] = now_seconds
                _atomic_json(path, document, max_artifact_bytes=max_artifact_bytes)
                continue
        os.makedirs(cancelled, mode=0o700, exist_ok=True)
        _validate_private_directory(cancelled, "queue state directory", tighten=True)
        document["delivery_state"] = "cancelled"
        document["cancel_reason"] = "expired"
        document["cancel_detail"] = _bounded_cancel_reason(detail)
        document["cancelled_at"] = now_seconds
        _atomic_json(path, document, max_artifact_bytes=max_artifact_bytes)
        _transition(path, os.path.join(cancelled, name), max_artifact_bytes=max_artifact_bytes)
        # Expiry used to leave a tombstone standing beside the
        # cancelled copy it had just made; a live duplicate or a
        # barrier filing still keeps it.
        _consume_spent_tombstone(root, name)
        expired.append(name[:-5])
    return expired, settled_ids


def _load(path: str, *, max_artifact_bytes: int | None = None) -> dict[str, object]:
    raw = _read_queue_json(
        path, "queued message", require_private=False,
        max_artifact_bytes=max_artifact_bytes,
    )
    if (
        not isinstance(raw, dict)
        or not isinstance(raw.get("text"), str)
        or not raw["text"]
    ):
        raise AgentDeliveryError(
            f"queued message {display_path(path)} must have a nonempty string text field"
        )
    if "id" in raw and not isinstance(raw["id"], str):
        raise AgentDeliveryError(f"queued message {display_path(path)} has a non-string id field")
    return {str(key): value for key, value in raw.items()}


def _queue_order(path: str, max_artifact_bytes: int | None) -> tuple[bool, float, str]:
    """Sort key that makes ``drain`` take the inbox in the order its prompts were queued.

    Entries go by ``queued_at``, then by file name. A chat request's file is named
    for its key, a hash, so name order alone is not the order of arrival. An entry
    without a finite numeric ``queued_at`` goes first, by name: one in the subagent
    message shape that ``agentctl.foreign`` writes, which numbers its file names in
    sequence and records ``queued_at`` as text, if at all, or one that cannot be
    read, which the drain loop then quarantines, or refuses when it exceeds
    ``max_artifact_bytes``, as before.
    """
    try:
        document = _read_queue_json(
            path, "queued message", require_private=False,
            max_artifact_bytes=max_artifact_bytes,
        )
    except AgentDeliveryError:
        return (False, 0.0, path)
    queued_at = document.get("queued_at") if isinstance(document, dict) else None
    if isinstance(queued_at, bool) or not isinstance(queued_at, (int, float)):
        return (False, 0.0, path)
    try:
        seconds = float(queued_at)
    except OverflowError:
        return (False, 0.0, path)
    if not math.isfinite(seconds):
        return (False, 0.0, path)
    return (True, seconds, path)


#: Largest prompt ``agentctl send`` types into an interactive agent, in bytes (#705
#: oversized-prompt): agentctl types a prompt through one Herdr call, whose argument the system
#: refuses over 128 KiB, so a larger one could never be typed.
MAX_TYPED_PROMPT_BYTES = 120 * 1024

#: Prompt size above which ``agentctl send`` warns (#705 oversized-prompt): every harness shows
#: a paste this long collapsed, and Muse caps it in its transcript.
LARGE_PROMPT_BYTES = 16 * 1024


def prompt_size_check(text: str) -> str | None:
    """Check the size of a prompt for an interactive agent (#705 oversized-prompt).

    Raise ``ValueError`` over ``MAX_TYPED_PROMPT_BYTES``; return a warning over
    ``LARGE_PROMPT_BYTES``; else ``None``.
    """
    size = len(text.encode("utf-8"))
    if size > MAX_TYPED_PROMPT_BYTES:
        raise ValueError(
            f"the prompt is {size} bytes, over the {MAX_TYPED_PROMPT_BYTES}-byte limit for an "
            "interactive agent: agentctl types a prompt through one Herdr call, and the system "
            "refuses a single argument over 128 KiB, so nothing was queued; write the content "
            "to a file and send a short prompt that names the file"
        )
    if size > LARGE_PROMPT_BYTES:
        return (
            f"the prompt is {-(-size // 1024)} KiB; every harness shows a paste this long "
            "collapsed ([Pasted text] in Claude Code, [Pasted Content] in Muse and Codex) and "
            "Muse caps it in its transcript, so neither the agent nor a person watching may "
            "read it whole; consider writing the content to a file and sending a short prompt "
            "that names the file"
        )
    return None


def _shown_text(text: str, message_id: str | None) -> str:
    """``text`` under the queue's text rule, closing note included (#2804).

    Control and direction characters as ``\\u{hex}`` escapes, line
    breaks as line feeds, tabs and line feeds kept. This edition's
    own drain still types the stored text, which predates the
    orientation work; the refusal below measures the shown text
    anyway, because a Rust drain usually meets the queue and it's
    that drain's refusal a start has to predict.
    """
    shown: list[str] = []
    escaped = 0
    at = 0
    while at < len(text):
        character = text[at]
        at += 1
        if character == "\r":
            at += int(at < len(text) and text[at] == "\n")  # \r\n is one break
            shown.append("\n")
        elif character in "\x85\u2028\u2029":
            shown.append("\n")
        elif character not in "\n\t" and (
                unicodedata.category(character) == "Cc"
                or "\u202a" <= character <= "\u202e"
                or "\u2066" <= character <= "\u2069"):
            shown.append(f"\\u{{{ord(character):x}}}")
            escaped += 1
        else:
            shown.append(character)
    result = "".join(shown)
    if not escaped:
        return result
    what = ("1 control or direction character" if escaped == 1
            else f"{escaped} control or direction characters")
    note = (f"[agentctl: {what} shown as \\u{{..}} escapes; the exact text is kept "
            f"with queue message {message_id}]" if message_id is not None
            else f"[agentctl: {what} shown as \\u{{..}} escapes]")
    return result + ("" if result.endswith("\n") else "\n") + note


def enqueue_refusal(text: str, limit: int | None = MAX_TYPED_PROMPT_BYTES) -> str | None:
    """Why ``text`` can't be queued for an interactive agent, if it can't.

    The exact refusal a start applies before it queues (#2804), sized
    with the longest message identifier so the check holds whatever
    identifier the queue gives it: blank, or too large once the text
    rule has escaped its control characters. Measuring the raw brief
    instead would miss that expansion, which is how a near-limit
    brief used to pass a preflight and refuse at the queue.
    """
    from agentctl.orientation import RUST_WHITESPACE

    shown = _shown_text(text, "x" * 255)
    if not shown.strip(RUST_WHITESPACE):
        return "the prompt text is blank (white space only); nothing was queued"
    size = len(shown.encode("utf-8"))
    if limit is not None and size > limit:
        return (f"the prompt is {size} bytes with its control and direction characters "
                f"shown as escapes, over the {limit}-byte limit for one typed prompt; "
                "nothing was queued")
    return None


def _typed_text(document: dict[str, object]) -> str:
    """The text a drain types: the stored text, except that a chat request prompt the Rust bridge
    queued with its message's create time gets its opening decided now (see prompt_time)."""
    return _retime_prompt(str(document["text"]), document.get("sent_at"), document.get("opening"))


def _delivery_attempts(document: dict[str, object], path: str) -> int:
    """Read the current or legacy attempt count as one strict unsigned 64-bit integer."""

    key = "delivery_attempts" if "delivery_attempts" in document else "tui_delivery_attempts"
    if key not in document:
        return 0
    value = document[key]
    if type(value) is not int or not 0 <= value <= _U64_MAX:
        raise AgentDeliveryError(
            f"queued message {display_path(path)} has an invalid nonnegative integer {key} field"
        )
    return value


def _wait_ready(
    client: HerdrClient,
    target: Target,
    timeout: float,
    *,
    sleep: Callable[[float], None],
    monotonic: Callable[[], float],
    locked_pane_id: str,
    initial_info: AgentPaneInfo | None = None,
    accept_working: bool = False,
    allow_followups: bool = True,
    occupied_ending: bool = False,
) -> AgentPaneInfo:
    # occupied_ending: this look serves a real readiness budget even when
    # its own timeout is zero, so a foreign draft keeps #1775's clear
    # outcome rather than probe wording (#3412).
    occupied_ending = occupied_ending or timeout > 0
    deadline = monotonic() + timeout
    while True:
        info = initial_info if initial_info is not None else resolve_target(client, target)
        initial_info = None
        if info.pane_id != locked_pane_id:
            raise AgentDeliveryError(
                f"target moved from locked pane {locked_pane_id!r} to {info.pane_id!r}"
            )
        if info.status in ("idle", "done"):
            return info
        from agentctl.harness_tui import State, harness_tui
        from agentctl.tui_prompts import blocked_hint
        adapter = harness_tui(info.agent)
        if (allow_followups and info.status == "working" and adapter is not None
                and adapter.working_followups and (accept_working or info.agent == "codex")):
            # Native status alone cannot distinguish a question from a working composer.
            if info.agent == "claude":
                return info
            # Best-effort (#2874): a screen that cannot be read proves
            # neither readiness nor a question, so the wait continues to
            # its bound instead of raising out of the drain.
            try:
                view = adapter.classify(client.read(info.pane_id, source="visible", lines=200))
            except Exception:
                view = None
            if view is not None and view.state in (State.WORKING, State.IDLE):
                return info
            if view is not None and view.state == State.QUESTION:
                raise AgentDeliveryError(f"pane {info.pane_id} is blocked; {blocked_hint(view)}")
        codex_ready = getattr(client, "codex_idle_ready", None)
        try:
            codex_is_ready = bool(
                info.agent == "codex" and info.status == "unknown"
                and callable(codex_ready) and codex_ready(info))
        except Exception:
            codex_is_ready = False
        if codex_is_ready:
            return info
        if info.status == "blocked":
            detail = "Inspect agentctl prompts NAME; unsupported forms require interactive attention."
            if adapter is not None:
                try:
                    detail = blocked_hint(adapter.classify(client.read(info.pane_id, source="visible", lines=200)))
                except Exception as exc:
                    detail += f" Screen read failed: {exc}"
            raise AgentDeliveryError(f"pane {info.pane_id} is blocked; {detail}")
        if info.status == "staged" and occupied_ending:
            # A staged pane holds a draft this edition may not submit: the
            # composer is occupied, and waiting out a real readiness timeout
            # behind the caller's lifecycle lock cannot clear it (#1775 (a)).
            # Name it and stop; the prompt stays pending for a later drain.
            # A probe with no real budget behind it keeps its wording.
            # A person's draft is described, never quoted, as everywhere
            # else in agentctl.
            try:
                from agentctl.submission import composer_view

                composer = composer_view(
                    info.agent or "",
                    client.read(info.pane_id, source="visible", lines=200),
                )
            except Exception:
                composer = None
            draft = composer.composer_solid.strip() if composer is not None else ""
            if draft:
                rows = len(draft.splitlines())
                raise AgentDeliveryError(
                    f"pane {info.pane_id} composer occupied: "
                    f"{len(draft)} characters on {rows} row(s); "
                    "the draft was left alone and nothing was typed — "
                    "the prompt stays pending until the composer clears"
                )
        if monotonic() >= deadline:
            raise AgentDeliveryError(
                f"pane {info.pane_id} did not become idle/done within {timeout:g}s; last status={info.status}"
            )
        sleep(min(0.25, max(0.0, deadline - monotonic())))


@dataclass(frozen=True)
class _PlainRecipientPin:
    """What a plain drain pins at claim time (#1596 readback-composer-raw-clients).

    The exact pane and, when reported, its terminal, anchored by the
    harness process when one is obtainable and otherwise by the reported
    session. The readiness harness and session are kept either way:
    before typing they must still hold, because the process capture
    ignores the kind it is handed and a swap between readiness and
    that capture would otherwise pin the replacement. Afterwards a
    process anchor stands alone, so a slash clear may change the
    session in the same program. Cwd, tab, and workspace stay
    unpinned, because a move does not change the recipient.
    """

    pane_id: str
    terminal_id: str | None
    agent: str | None
    process: CustomProcessIdentity | None
    session: tuple[str | None, str] | None


def _plain_recipient_pin(client: HerdrClient, info: AgentPaneInfo) -> _PlainRecipientPin | None:
    """Pin a plain target after readiness, or ``None`` for a guarded client.

    A workspace client verifies its recorded recipient around every
    effect, so it gets no second, weaker check. An unanchored plain pane
    refuses before typing, as a managed unanchored record does.
    """
    if getattr(client, "recipient_guarded", False):
        return None
    process: CustomProcessIdentity | None = None
    identity = getattr(client, "harness_identity", None)
    if callable(identity):
        try:
            observed = identity(info.pane_id, info.agent or info.session_agent or "")
        except Exception:
            observed = None  # not obtainable; the reported session may anchor
        if isinstance(observed, CustomProcessIdentity):
            process = observed
    session = (None if not info.session_value
               else (info.session_agent, info.session_value))
    if process is None and session is None:
        raise _NotStaged(
            f"refusing input to pane {info.pane_id}: it pins no harness process or "
            "reported session, so a replacement in the same pane could not be told "
            "apart; nothing was typed"
        )
    return _PlainRecipientPin(info.pane_id, info.terminal_id, info.agent, process, session)


def _check_plain_recipient(
    client: HerdrClient, pin: _PlainRecipientPin, *, before_typing: bool = False,
) -> None:
    """Recheck the exact pinned pane, never a target resolution that may move.

    Before typing, the harness and reported session must still be the
    readiness ones, so a swap between readiness and the process capture
    cannot pin the replacement. Afterwards a process anchor stands
    alone, because a slash clear may change the session in the same
    process; a session anchor must still report that session.
    """
    info = client.pane_info(pin.pane_id)
    failures: list[str] = []
    if info.pane_id != pin.pane_id:
        failures.append(f"pane is {info.pane_id!r}, pinned {pin.pane_id!r}")
    if pin.terminal_id is not None and info.terminal_id != pin.terminal_id:
        failures.append(f"terminal is {info.terminal_id!r}, pinned {pin.terminal_id!r}")
    if before_typing and pin.agent is not None and info.agent != pin.agent:
        failures.append(f"harness is {info.agent!r}, pinned {pin.agent!r}")
    if ((before_typing or pin.process is None) and pin.session is not None
            and (info.session_agent, info.session_value) != pin.session):
        failures.append(
            f"native session is {info.session_agent!r}/{info.session_value!r}, "
            f"pinned {pin.session[0]!r}/{pin.session[1]!r}")
    if failures:
        raise RecipientChanged("; ".join(failures))
    if pin.process is not None and not client.verify_harness_identity(
            pin.pane_id, pin.process):
        raise RecipientChanged(
            f"the pinned harness process (pid {pin.process.pid}) is no longer a "
            f"foreground process of pane {pin.pane_id}")


def _deliver_one(
    client: HerdrClient,
    info: AgentPaneInfo,
    text: str,
    *,
    working_timeout: float,
) -> tuple[bool, str | None]:
    """Type one prompt; give whether its submission was proved admitted
    (#2615 chat-receipt-reaction-missing) and the screen evidence that
    proved it, when there is any (#3160 delivered-transcript-proof)."""
    # A plain client gets a claim-time pin here, after readiness and before
    # the first effect (#1596 readback-composer-raw-clients). This detects
    # a swap around the write; it cannot prevent the one wrong write.
    pin = _plain_recipient_pin(client, info)
    if pin is not None:
        try:
            _check_plain_recipient(client, pin, before_typing=True)
        except Exception as exc:
            raise _NotStaged(
                f"pane {info.pane_id} recipient check failed before typing: "
                f"{exc}; nothing was typed") from exc

    def post_failure() -> str | None:
        if pin is None:
            return None
        try:
            _check_plain_recipient(client, pin)
        except Exception as exc:
            return str(exc) or exc.__class__.__name__
        return None

    def changed(detail: str) -> _PossiblySubmitted:
        return _PossiblySubmitted(
            f"pane {info.pane_id} recipient check failed after submission: "
            f"{detail}; prompt may have been submitted",
            recipient_changed=True)

    try:
        from agentctl.harness_tui import harness_tui
        adapter = harness_tui(info.agent)
        key = adapter.working_submit_key if adapter is not None and info.status == "working" else None
        with working_followup(key):
            receipt = client.prompt_agent(info.pane_id, text)
    except PromptNotStaged as exc:
        raise _NotStaged(str(exc)) from exc
    except MisrouteRecovered as exc:
        raise _Misrouted(str(exc)) from exc
    except ProbableMisroute as exc:
        raise _PossiblySubmitted(
            f"pane {info.pane_id}: PROBABLE MISROUTE, quarantined: {exc}", misroute=True,
        ) from exc
    except RecipientChanged as exc:
        raise _PossiblySubmitted(
            f"pane {info.pane_id} agent-prompt outcome is unknown; prompt may have been submitted: {exc}",
            recipient_changed=True,
        ) from exc
    except Exception as exc:
        # The terminal server may have accepted the atomic text+Enter before the client lost its
        # response. Once agent.prompt is entered, failure is ambiguous and must never be retried.
        # A recipient that no longer holds also bars pane screen rescue.
        failure = post_failure()
        raise _PossiblySubmitted(
            f"pane {info.pane_id} agent-prompt outcome is unknown; prompt may have been submitted: {exc}"
            + (f"; recipient check after submission: {failure}" if failure else ""),
            recipient_changed=failure is not None,
        ) from exc
    if isinstance(receipt, SubmissionReceipt):
        # The screen already proved the prompt left the composer. A lifecycle
        # transition adds nothing and is absent when the agent queues the prompt.
        # Even a printed receipt credits only the pinned recipient.
        failure = post_failure()
        if failure is not None:
            raise changed(failure)
        return True, receipt.evidence
    try:
        client.wait_agent_status(info.pane_id, "working", max(1, int(working_timeout * 1000)))
    except MisrouteRecovered as exc:
        # A confirmation key (such as a goal-replacement Enter) reached the wrong program.
        raise _Misrouted(str(exc)) from exc
    except ProbableMisroute as exc:
        raise _PossiblySubmitted(
            f"pane {info.pane_id}: PROBABLE MISROUTE, quarantined: {exc}", misroute=True,
        ) from exc
    except RecipientChanged as exc:
        # The confirmation came from a pane that no longer holds the
        # recipient: pane-level screen evidence cannot attribute the prompt
        # to the intended program (#2874/#2875).
        raise _PossiblySubmitted(
            f"pane {info.pane_id} did not confirm idle/done -> working submission: {exc}",
            recipient_changed=True,
        ) from exc
    except Exception as exc:
        # Confirmation failed after the prompt was written (#2874): the
        # submission is ambiguous whatever the failure's shape, so it
        # files as possibly submitted instead of raising out of the drain.
        failure = post_failure()
        raise _PossiblySubmitted(
            f"pane {info.pane_id} did not confirm idle/done -> working submission: {exc}"
            + (f"; recipient check after submission: {failure}" if failure else ""),
            recipient_changed=failure is not None,
        ) from exc
    failure = post_failure()
    if failure is not None:
        raise changed(failure)
    proves = getattr(client, "working_wait_proves_printed", None)
    return (bool(proves()) if proves is not None else False), None


def _ordinary_queued(document: dict[str, object]) -> bool:
    """Whether a queued document is ordinary work behind a held slash (#3180).

    An ordering item isn't: the slash's own orientation can't pass it,
    and a barrier means the slash itself is held, so neither may turn
    a slash wait into a probe or swell the count status reports.
    """
    return (DELIVERY_ORDER not in document and isinstance(document.get("text"), str)
            and _slash_command(document) is None)


def _file_invalid_order(
    path: str, failed: str, document: dict[str, object], why: str, *,
    max_artifact_bytes: int | None,
) -> str:
    """File a malformed-order head invalid, at its own turn.

    It then keeps holding the queue from ``failed/``, because the
    teaching is still the teaching however its order was written.
    Nothing of it
    was typed, so the filing records proven-not, as the Rust
    ``invalid_message`` filing does, and the field stays on the
    record for whoever reads the receipt.
    """
    detail = (f"invalid delivery_order: {why}; the prompt was never typed, and "
              "nothing behind it typed first")
    typing_began = any(field in document for field in
                       ("typing_began", "paste_started_at", *_WRITTEN_STAMPS))
    for field in ("possibly_submitted", "inflight_at", "paste_tracking",
                  "inflight_from", "paste_started_at", "delivery_claimed_at"):
        document.pop(field, None)
    document["delivery_error"] = _bounded_error(detail, max_artifact_bytes)
    document["delivery_failed_at"] = time.time()
    _record_reach(document, REACHED_PROVEN_NOT,
                  "nothing was typed into the target pane", "")
    document.pop("delivery_pane", None)
    if typing_began:
        document["typing_began"] = True
    _atomic_json(path, document, max_artifact_bytes=max_artifact_bytes)
    failed_path = _transition_into_failed(
        os.path.dirname(failed), path, max_artifact_bytes=max_artifact_bytes)
    _failed_metadata(failed_path, outcome="invalid_message", error=detail,
                     max_artifact_bytes=max_artifact_bytes)
    return detail


#: The queue's own attempt bound. A smaller per-call budget is a caller's
#: re-probe limit, and the next ordinary drain still owns the item.
DEFAULT_MAX_ATTEMPTS = 3


def _file_out_of_attempts(
    path: str, failed: str, document: dict[str, object], detail: str, *,
    max_artifact_bytes: int | None,
) -> None:
    """File an item at the queue's attempt bound, as the Rust edition does.

    The reach verdict comes from the stamps its earlier attempts left.
    The filing never qualifies for a requeue, because an earlier attempt
    may have typed what a later look can't see; transcript proof can
    still reclassify it, and cancel releases a barrier it holds. Filing
    a barrier is safe only because the gate ranks it in ``failed/``.
    """
    typing_began = any(field in document for field in
                       ("typing_began", "paste_started_at", *_WRITTEN_STAMPS))
    if _recovered_reach(document)[0] == REACHED_PROVEN:
        verdict, evidence = REACHED_PROVEN, (
            "an earlier attempt recorded Herdr confirming its input in the target "
            "pane; filed when its delivery attempts ran out")
    else:
        verdict, evidence = REACHED_UNPROVEN, (
            "its delivery attempts ran out and its stamps do not prove whether "
            "earlier attempts reached the target pane")
    pane = document.get("delivery_pane")
    for field in ("possibly_submitted", "inflight_at", "paste_tracking",
                  "inflight_from", "paste_started_at", "delivery_claimed_at"):
        document.pop(field, None)
    document["possibly_submitted"] = True
    document["delivery_error"] = _bounded_error(detail, max_artifact_bytes)
    document["delivery_failed_at"] = time.time()
    _record_reach(document, verdict, evidence, "")
    if isinstance(pane, str):
        document["delivery_pane"] = pane
    else:
        document.pop("delivery_pane", None)
    if typing_began:
        document["typing_began"] = True
    _atomic_json(path, document, max_artifact_bytes=max_artifact_bytes)
    failed_path = _transition_into_failed(
        os.path.dirname(failed), path, max_artifact_bytes=max_artifact_bytes)
    _failed_metadata(failed_path, outcome="possibly_submitted", error=detail,
                     max_artifact_bytes=max_artifact_bytes)


def _count_reclassified(
    delivered: list[str], reclassified: list[str], identifiers: list[str],
) -> None:
    """Count work this drain proved delivered without typing it.

    The probe loop's merge needs the split, so an earlier probe's
    quarantine leaves the list whatever settled the prompt: transcript
    proof, a processed record, expiry's settlement, or the claim's
    duplicate judgment (#3412).
    """
    for identifier in identifiers:
        if identifier not in reclassified:
            reclassified.append(identifier)
        if identifier not in delivered:
            delivered.append(identifier)


def _attempt_bound(
    root: str, path: str, failed: str, document: dict[str, object],
    identifier: str, attempts: int, max_attempts: int, *,
    max_artifact_bytes: int | None,
) -> tuple[str, str | None]:
    """Judge the attempt count for a pending prompt, delivery lock held.

    A drain asks twice — at the item's turn, and again on the
    document the reload judgment left after the readiness wait, when
    a copy that arrived while the lock was dropped can have spent
    the count — so the asks share this one bound reading. That isn't
    the standing answer whole, because the reload has already run
    the delivery-order gate before a deadline alone gets here, where
    the turn asks the set-aside reading first. Rust's
    ``attempt_bound`` answers the bound the same way, though it asks
    about a clear count's deadline at its last look before typing
    instead; asking here
    keeps a transcript baseline and the at-most-once stamps out of a
    record nothing typed. Returns ``clear``, ``filed``,
    ``cancelled`` with the identifier it went aside under, or
    ``blocked`` with the words the drain result carries, so a spent
    prompt can never end pending under a result that reads delivered.
    """
    # A retirement or a deadline that landed while this item was read
    # wins over the bound, spent or clear: filing it, writing it
    # pending, or typing it would each answer against the word that
    # settled it (#2022). Rust asks `set_aside_reason`, which covers
    # a passed or invalid `not_after` beside the retirement; this
    # edition asked `_retired` alone, so a hand edit during the
    # readiness wait filed a spent prompt possibly submitted and
    # typed a clear one whose writer had said it was too late.
    aside = _set_aside_reason(root, os.path.basename(path), document)
    if aside is not None:
        reason, detail = aside
        return "cancelled", (
            _set_aside(root, path, document, reason, detail,
                       max_artifact_bytes=max_artifact_bytes)
            if os.path.exists(path) else identifier)
    if attempts < max_attempts:
        return "clear", None
    # At the queue's own bound the prompt is filed, in both editions,
    # and the prompts behind an ordinary one go on. Behind a barrier
    # they don't: the gate ranks the filing beside the pending
    # barriers, so the queue stays held until an operator requeues or
    # cancels the teaching. Under a caller's smaller budget it stays
    # pending and this drain stops, as before.
    if max_attempts >= DEFAULT_MAX_ATTEMPTS:
        _file_out_of_attempts(
            path, failed, document,
            f"out_of_attempts: message {identifier} reached the maximum "
            f"delivery-attempt count ({attempts} >= {max_attempts}); "
            "it will not be retried",
            max_artifact_bytes=max_artifact_bytes)
        return "filed", None
    blocked = _bounded_error(
        f"message {identifier} reached the maximum delivery-attempt count "
        f"({attempts} >= {max_attempts}); retained pending",
        max_artifact_bytes,
    )
    if (document.get("delivery_state") != "pending"
            or document.get("delivery_error") != blocked):
        document["delivery_state"] = "pending"
        document["delivery_error"] = blocked
        document["delivery_blocked_at"] = time.time()
        _atomic_json(path, document, max_artifact_bytes=max_artifact_bytes)
    return "blocked", blocked


def drain(
    client: HerdrClient,
    target: Target,
    root: str,
    *,
    ready_timeout: float = 900.0,
    working_timeout: float = 30.0,
    max_attempts: int = DEFAULT_MAX_ATTEMPTS,
    max_artifact_bytes: int | None = None,
    sleep: Callable[[float], None] = time.sleep,
    monotonic: Callable[[], float] = time.monotonic,
    atomic_policy: AtomicWritePolicy | None = None,
    allow_legacy_workspace_binding: bool = False,
    deliver_while_working: bool = False,
    deadline: float | None = None,
    pending_expiry: float | None = None, pace_messages: bool = False,
    pacing_budget: int = 12, pacing_state_dir: str | None = None,
    pacing_recipient: str | None = None, _probe_occupied_ending: bool = False,
    stop_after: str | None = None,
) -> QueueResult:
    """Drain a queue, optionally sharing a bounded atomic staging domain.

    With `deadline` (seconds from the call), the delivery-lock,
    pane-lock and readiness waits before typing give up by then
    (#2036, #2640), the first pane lock included. It isn't a loop-head
    stop: a lock wait attempts before it checks the
    deadline and readiness keeps a zero-length probe, so free locks
    and an idle pane can still type past it. A refusal isn't pending
    by promise either, since the set-aside reading asks first and a
    permanent block can file at its bound; busyness stays pending.
    A prompt already being typed is typed to its end first, never cut
    mid-typing (#2874), and its commit is not abandoned at the
    deadline.

    ``_probe_occupied_ending`` is internal: this zero-timeout probe serves a managed
    loop's real readiness budget, so a staged foreign draft earns #1775's
    composer-occupied ending instead of probe wording (#3412). Every
    readiness look the probe makes carries that ending — a slash with
    ordinary work behind it and the recheck after a yield included,
    because the loop treats probe wording as a wait and only a working
    pane holds a slash. A genuine zero budget, and a direct call, keep
    probe wording.

    With ``deliver_while_working``, a Claude Code pane that is working is also typed into and
    Claude Code queues the prompt; one it never accepts is taken back out and stays pending.
    Codex ordinary follow-ups use its working composer by default. Slash commands and unsupported
    harnesses still wait for idle or done.

    With ``stop_after``, the drain stops once that prompt has had its
    turn, whatever came of it. A slash start uses it for the brief,
    so the orientation behind a delivered ``/compact`` doesn't hold
    the start for a full readiness wait; the delivery-order gate,
    not this bound, is what keeps the pair in order.
    """
    with atomic_write_policy(atomic_policy):
        return _drain(client, target, root, ready_timeout=ready_timeout,
                      working_timeout=working_timeout, max_attempts=max_attempts,
                      max_artifact_bytes=max_artifact_bytes, sleep=sleep,
                      monotonic=monotonic,
                      allow_legacy_workspace_binding=allow_legacy_workspace_binding,
                      deliver_while_working=deliver_while_working,
                      deadline=deadline, pending_expiry=pending_expiry, pace_messages=pace_messages,
                      pacing_budget=pacing_budget, pacing_state_dir=pacing_state_dir,
                      pacing_recipient=pacing_recipient,
                      probe_occupied_ending=_probe_occupied_ending,
                      stop_after=stop_after)


def _drain(
    client: HerdrClient, target: Target, root: str, *, ready_timeout: float,
    working_timeout: float, max_attempts: int, max_artifact_bytes: int | None,
    sleep: Callable[[float], None], monotonic: Callable[[], float],
    allow_legacy_workspace_binding: bool, deliver_while_working: bool = False,
    deadline: float | None = None, pending_expiry: float | None = None,
    pace_messages: bool = False, pacing_budget: int = 12,
    pacing_state_dir: str | None = None, pacing_recipient: str | None = None,
    probe_occupied_ending: bool = False,
    stop_after: str | None = None,
) -> QueueResult:
    """Serialize and drain a FIFO; poison prompts are retained in ``failed``.

    An optional byte limit applies to message, target, and error-sidecar JSON
    writes before temporary files are created. Bounded diagnostics retain at most
    ``QUEUE_ERROR_MAX_BYTES`` UTF-8 bytes. Oversized existing artifacts are left
    intact; a failed post-submission update retains the durable inflight barrier.
    """
    max_artifact_bytes = _effective_artifact_limit(max_artifact_bytes)
    deadline_end = None if deadline is None else monotonic() + deadline

    _refuse_queue_lanes(root)
    directory_identity = _bind_queue(
        root, target, max_artifact_bytes=max_artifact_bytes,
        allow_legacy_workspace_binding=allow_legacy_workspace_binding,
    )
    inbox, inflight, processed, failed = _dirs(root)
    lock_path = os.path.join(root, ".delivery.lock")
    delivered: list[str] = []
    quarantined: list[str] = []
    cancelled: list[str] = []
    reclassified: list[str] = []
    blocked: str | None = None
    # The first slash a working pane held while ordinary prompts passed
    # it (#3180): the result names it when nothing later blocked it.
    held_slash: str | None = None
    # The first prompt a delivery order held, so the result can name
    # the gate even when a readiness refusal stopped the drain first.
    held_order: tuple[str, str] | None = None
    # The first prompt duplicate copies held: other work may pass an
    # ordinary hold, so the result has to name it rather than reading
    # delivered with the prompt still pending.
    held_duplicate: tuple[str, str] | None = None
    pending_paths: list[str] = []
    descriptor = _open_private_lock(lock_path, "queue delivery lock")
    target_lock: _TargetLock | None = None
    locked_pane_id = ""
    initial_info: AgentPaneInfo | None = None
    # This drain's own counted delivery hold, when it has one.  Every
    # release goes through the counted registry (#2640): a raw LOCK_UN
    # once left the hold registered, so the next relock in the thread
    # was a no-op and the claim ran without the lock.  A caller that
    # already holds delivery keeps it for the whole drain instead, so
    # the pane is then taken after delivery and nothing is yielded.
    delivery_took: bool | None = None
    delivery_outer = False

    def _note_delivery(took: bool) -> None:
        nonlocal delivery_took, delivery_outer
        if took:
            delivery_took = True
        else:
            delivery_outer = True
        _verify_queue_lock(root, directory_identity, lock_path, descriptor,
                           "queue delivery lock")

    def _take_delivery(*, bounded: bool = True) -> None:
        if delivery_outer or delivery_took is not None:
            return
        _note_delivery(_acquire_flock_bounded(
            descriptor, deadline=deadline_end if bounded else None, sleep=sleep,
            monotonic=monotonic, purpose="queue delivery lock",
        ))

    def _release_delivery() -> None:
        nonlocal delivery_took
        if delivery_took is not None:
            _release_flock(descriptor, delivery_took)
            delivery_took = None

    def _retake_delivery(*, bounded: bool = True) -> bool:
        """Hold delivery again, yielding the pane first when it is held.

        True when the pane was released and retaken, so nothing read
        under it before the yield may be trusted without a recheck
        (#2640).  Delivery is tried without waiting under the pane; a
        holder may itself be waiting for this pane in the documented
        order (rename, move, repair, revive), and with no deadline a
        wait here would be permanent, as the post-typing wait always
        was.  Only the exact pane is retaken, never a fresh resolution
        that could lock a different pane than the one typed into.  A
        bounded retake bounds both waits by the drain's deadline, so
        it never holds delivery past that deadline waiting for the
        pane; the post-typing commit is unbounded instead.
        """
        nonlocal target_lock
        if delivery_outer:
            return False
        took = _try_acquire_flock(descriptor)
        if took is not None:
            _note_delivery(took)
            return False
        if target_lock is None:
            _take_delivery(bounded=bounded)
            return False
        target_lock.close()
        target_lock = None
        _take_delivery(bounded=bounded)
        target_lock = _lock_target_bounded(
            locked_pane_id, "host-wide target lock",
            deadline=deadline_end if bounded else None,
            sleep=sleep, monotonic=monotonic,
        )
        return True

    try:
        _take_delivery()
        policy = _ACTIVE_ATOMIC_POLICY.get()
        if policy is not None:
            # enqueue's create-only final may still share the fixed slot after
            # a crash. Recover under delivery -> atomic before bounded reads
            # can mistake that committed prompt for an unsafe hardlink.
            with atomic_write_recovery(policy):
                pass
        # The work a standing barrier holds takes its pending-bound
        # exemption before recovery, expiry, proof or typing can settle
        # that barrier, as in Rust. This drain already refused the
        # lanes it doesn't honour, so no inbox.v2 copy is written here.
        _record_delivery_order_holds(root, max_artifact_bytes)
        quarantined.extend(_recover_inflight(inflight, failed, max_artifact_bytes=max_artifact_bytes))
        # A failed barrier a processed record already answers settles
        # here, released or not and target or none, since the proof
        # scan below needs a readable pane and sees holding barriers
        # alone.
        _count_reclassified(
            delivered, reclassified,
            _settle_processed_failed_barriers(root, max_artifact_bytes))
        quarantined[:] = [i for i in quarantined if i not in reclassified]
        # Prompts past the pending bound end set aside untyped before this drain
        # types anything (#2874), and a filing the transcript now proves delivered
        # is reclassified (#2875).
        if pending_expiry is not None:
            expired, settled_ids = _expire_pending(
                root, pending_expiry, time.time(), max_artifact_bytes=max_artifact_bytes)
            cancelled.extend(expired)
            _count_reclassified(delivered, reclassified, settled_ids)
        try:
            # A queue whose filings reclassification couldn't touch has
            # nothing for it to do, and resolving the pane costs several
            # Herdr calls under the locks (#3412). Only the scan and the
            # resolve are best-effort here; the settlement below isn't.
            proof_info = (resolve_target(client, target)
                          if _has_reclassification_work(root, max_artifact_bytes)
                          else None)
        except Exception:
            # A target that cannot be read proves nothing and leaves
            # filings as they stand (#2874/#2875). A settlement that
            # starts is another matter: its failure reaches the drain
            # rather than leaving a rewritten archive nobody retries.
            proof_info = None
        if proof_info is not None:
            proved = reclassify_unproven(
                client, proof_info, root, max_artifact_bytes=max_artifact_bytes)
            # An item recovery had just quarantined leaves that list
            # too, because it isn't retained in failed/ any more.
            quarantined[:] = [i for i in quarantined if i not in proved]
            _count_reclassified(delivered, reclassified, proved)
        # Recovery, expiry and reclassification above can each settle
        # the last copy a tombstone named, and an older revive could
        # leave one standing beside a settled copy outright. The
        # spent ones go here, under the delivery lock. A waiting one
        # stays for the drain that honours it.
        _sweep_spent_tombstones(root)
        # This edition has no owner-first order, batching or priority
        # drain, so the delivery orders apply straight after queue
        # order. Selection only saves waits; the gate below decides
        # again at claim time.
        pending_paths = _delivery_ordered(sorted(
            (os.path.join(inbox, name) for name in os.listdir(inbox) if name.endswith(".json")),
            key=lambda path: _queue_order(path, max_artifact_bytes),
        ), max_artifact_bytes)
        stop_seen = False
        for path in pending_paths:
            if stop_seen:
                break
            stop_seen = os.path.basename(path)[:-5] == stop_after
            _check_artifact_size(path, max_artifact_bytes)
            # Every duplicate copy, judged at the item's own turn and
            # before set-asides, the gate, pacing or the attempt bound:
            # a pending copy of work that's already typed, being typed
            # or filed where it may have typed must never type again,
            # and a torn or disagreeing set errors with nothing moved
            # rather than quarantining one side of it. A lone item
            # keeps the quarantine below, since its bytes are the record.
            # A retirement falls through with a clear set, as Rust's
            # does: a count that isn't a count still quarantines the
            # raw bytes, and the set-aside reading below keeps a
            # tombstone's own reason, where setting it aside here
            # hardcoded "already retired" over the operator's words.
            document: dict[str, object] | None = None
            if _has_duplicate_copies(root, os.path.basename(path)[:-5]):
                judgment = _judge_pending_copies(
                    root, os.path.basename(path)[:-5], max_artifact_bytes)
                if judgment.kind == "settled":
                    _count_reclassified(
                        delivered, reclassified, [os.path.basename(path)[:-5]])
                    continue
                if judgment.kind == "held":
                    if held_duplicate is None:
                        held_duplicate = (os.path.basename(path)[:-5], judgment.detail)
                    continue
                document = judgment.document
            try:
                if document is None:
                    document = _load(path, max_artifact_bytes=max_artifact_bytes)
                attempts = _delivery_attempts(document, path)
            except AgentDeliveryError as exc:
                quarantined.append(
                    _quarantine_raw(
                        path, failed, outcome="invalid_message", error=str(exc),
                        max_artifact_bytes=max_artifact_bytes,
                    )
                )
                continue
            recorded_error = document.get("delivery_error")
            if isinstance(recorded_error, str):
                document["delivery_error"] = _bounded_error(recorded_error, max_artifact_bytes)
            identifier = str(document.get("id", os.path.basename(path)[:-5]))
            # A retired or expired prompt is set aside untyped, never
            # typed or written back (#2022), in Rust's order: its own
            # turn asks this before the gate, so a deadline that landed
            # after selection isn't held or filed malformed instead.
            # The reload below keeps Rust's other order, gate first.
            aside = _set_aside_reason(
                root, os.path.basename(path), document)
            if aside is not None:
                cancelled.append(_set_aside(
                    root, path, document, aside[0], aside[1],
                    max_artifact_bytes=max_artifact_bytes))
                continue
            # The delivery orders, judged before pacing, the attempt
            # bound or any readiness wait, and keyed by the file name
            # a dependency names. A held prompt isn't written back,
            # because its hold is a fact about the queue rather than a
            # pass it failed, and the next drain derives it again. A
            # malformed head files invalid here, at its own turn, and
            # then keeps holding the queue from failed/. An
            # cancellation or deadline above still wins over both.
            gate = _delivery_order_gate(
                root, os.path.basename(path)[:-5], document, max_artifact_bytes)
            if gate.kind == "held":
                if held_order is None:
                    held_order = (identifier, gate.render())
                continue
            if gate.kind == "malformed":
                _file_invalid_order(path, failed, document, gate.detail,
                                    max_artifact_bytes=max_artifact_bytes)
                quarantined.append(identifier)
                continue
            if pace_messages:
                done_documents = []
                for done in os.listdir(processed):
                    try:
                        done_documents.append(_load(os.path.join(processed, done), max_artifact_bytes=max_artifact_bytes))
                    except Exception:
                        continue
                if not _pacing_due(identifier, document, done_documents, time.time(),
                                   budget=pacing_budget, state_dir=pacing_state_dir,
                                   recipient=pacing_recipient):
                    continue
            bound, detail = _attempt_bound(
                root, path, failed, document, identifier, attempts, max_attempts,
                max_artifact_bytes=max_artifact_bytes)
            if bound == "filed":
                quarantined.append(identifier)
                continue
            if bound == "cancelled":
                cancelled.append(detail or identifier)
                continue
            if bound == "blocked":
                blocked = detail
                break
            while attempts < max_attempts:
                # Readiness is entirely pre-injection. Keep the artifact in inbox while the pane
                # is busy so a process death during an ordinary wait remains safely retryable.
                # The queue lock is released across the target-lock and readiness
                # waits (#1480); the item is still pending, so nothing is claimed
                # yet and a concurrent drain loses nothing.
                _release_delivery()
                # A slash command opens a harness menu, so it never goes to a working pane.
                accept_working = (deliver_while_working
                                  and not str(document.get("text", "")).lstrip().startswith("/"))
                allow_followups = not str(document.get("text", "")).lstrip().startswith("/")
                # The readiness budget the waits below have not spent yet.
                # Lock waits are not readiness, so they never eat it; the
                # deadline still caps readiness and bounds the delivery
                # and pane waits, the first pane lock included (#2640).
                # A slash with ordinary prompts behind it gets a probe,
                # not the drain's whole wait (#3180): those prompts don't
                # need an idle pane, so they mustn't wait out its budget
                # either. A slash with nothing ordinary behind it still
                # waits as before, and an owner's raw prompt keeps its
                # place among the owner's requests.
                slash = _slash_command(document)
                def _ordinary(later: str) -> bool:
                    try:
                        queued = _load(later, max_artifact_bytes=max_artifact_bytes)
                    except (AgentDeliveryError, OSError):
                        return False
                    # Its own orientation doesn't count, or a start
                    # that used to wait for a slow harness would fail
                    # pending at once.
                    return _ordinary_queued(queued)

                ordinary_behind = slash is not None and not (
                    document.get("raw") is True and _is_owner_prompt(identifier, document)
                ) and any(
                    _ordinary(later)
                    for later in pending_paths[pending_paths.index(path) + 1:]
                )
                ready_remaining = 0.0 if ordinary_behind else ready_timeout
                info: AgentPaneInfo | None = None
                readiness_error: AgentDeliveryError | HerdrUnavailable | None = None

                def _readiness(remaining: float, occupied: bool = False) -> AgentPaneInfo:
                    nonlocal target_lock, locked_pane_id, initial_info, ready_remaining
                    if target_lock is None:
                        # Resolve before choosing the lock so exact-pane and stable-session
                        # callers serialize on the same live pane. Re-resolve after acquisition
                        # and on every readiness poll so a moving session cannot escape the lock.
                        target_lock, locked_pane_id, initial_info = _lock_resolved_target(
                            client, target, deadline=deadline_end,
                            sleep=sleep, monotonic=monotonic,
                        )
                    started = monotonic()
                    try:
                        return _wait_ready(
                            client,
                            target,
                            remaining if deadline_end is None else min(
                                remaining, max(0.0, deadline_end - monotonic())),
                            sleep=sleep,
                            monotonic=monotonic,
                            locked_pane_id=locked_pane_id,
                            initial_info=initial_info,
                            accept_working=accept_working,
                            allow_followups=allow_followups,
                            occupied_ending=occupied,
                        )
                    finally:
                        initial_info = None
                        ready_remaining = max(
                            0.0, ready_remaining - (monotonic() - started))

                while True:
                    try:
                        # A probe serving a real budget names a foreign
                        # draft occupied wherever it looks (#3412). The
                        # slash rule cutting this wait to a probe is no
                        # exception: the ending fires only on a staged
                        # pane, only a working pane holds a slash, and the
                        # loop outside would treat probe wording as a wait
                        # for its whole budget.
                        info = _readiness(
                            ready_remaining, occupied=probe_occupied_ending)
                        readiness_error = None
                    except (AgentDeliveryError, HerdrUnavailable) as exc:
                        info = None
                        readiness_error = exc
                    if not _retake_delivery():
                        break
                    # The pane was yielded to a delivery holder and retaken
                    # after delivery, so the look above is stale (#2640):
                    # probe it again under both locks.  A pane that is
                    # ready now proceeds whatever the first look said; one
                    # that is not keeps a terminal or spent first look, and
                    # otherwise returns to the wait with its budget left.
                    try:
                        # The same ending as the primary look: a draft that
                        # arrived during the yield is a draft, not busyness
                        # for the loop to wait on (#3412).
                        info = _readiness(0.0, occupied=probe_occupied_ending)
                    except (AgentDeliveryError, HerdrUnavailable) as exc:
                        if (readiness_error is not None or ready_remaining <= 0
                                or (deadline_end is not None
                                    and monotonic() >= deadline_end)):
                            if readiness_error is None:
                                readiness_error = exc
                                info = None
                            break
                        _release_delivery()
                        continue
                    readiness_error = None
                    break
                if readiness_error is not None:
                    blocked = _bounded_error(str(readiness_error), max_artifact_bytes)
                    # Re-check the record's phase under the queue lock
                    # before writing it back (#1775 (c)): a prompt cancelled
                    # or moved while this drain waited only in memory must
                    # never be recreated in inbox/ as pending.
                    if not os.path.exists(path):
                        break
                    # A tombstone or cancelled copy can land while the
                    # pane is yielded and leave the inbox item behind,
                    # because cancellation cannot take delivery then
                    # (#2640), and a deadline this drain already read can
                    # pass during the wait.  Set it aside, never write it
                    # back as pending or count a blocked pass for it.
                    aside = _set_aside_reason(
                        root, os.path.basename(path), document)
                    if aside is not None:
                        cancelled.append(_set_aside(
                            root, path, document, aside[0], aside[1],
                            max_artifact_bytes=max_artifact_bytes))
                        blocked = None
                        break
                    # Write back only what changed: an unchanged busy
                    # artifact is not rewritten on every pass, while a
                    # permanent block's counted passes still persist (#2874).
                    changed = (document.get("delivery_state") != "pending"
                               or document.get("delivery_error") != blocked)
                    document["delivery_state"] = "pending"
                    document["delivery_error"] = blocked
                    if changed:
                        document["delivery_blocked_at"] = time.time()
                    # A permanent block counted over settled passes files the
                    # prompt, so its followers proceed (#2874); a busy lane
                    # never files for busyness.
                    blocked_before = {field: document.get(field) for field in (
                        "blocked_reason", "blocked_passes", "blocked_screen")}
                    screen_hash = _settled_screen_hash(client, locked_pane_id, blocked) if locked_pane_id else None
                    if _note_blocked(document, blocked, screen_hash):
                        _file_blocked(
                            root, path, document, blocked, locked_pane_id, attempts,
                            max_artifact_bytes=max_artifact_bytes,
                        )
                        quarantined.append(identifier)
                        blocked = None
                        break
                    if changed or any(document.get(field) != value
                                       for field, value in blocked_before.items()):
                        _atomic_json(path, document, max_artifact_bytes=max_artifact_bytes)
                    if (slash is not None and classify_blocked(blocked) == "busy"
                            and "last status=working" in blocked):
                        # Only a working pane holds this slash (#3180). The
                        # marker stands whether or not ordinary work waits
                        # behind it now, because a slash that goes stale
                        # after that work passed it is still the block to
                        # name. A dialog, a draft or any other refusal
                        # keeps its own reason and stops the drain above.
                        detail = _bounded_error(
                            f"{HEAD_OF_LINE_SLASH_HELD}: slash command {identifier} "
                            f"({slash}) waits for an idle pane; ordinary prompts "
                            f"behind it pass it: {blocked}",
                            max_artifact_bytes,
                        )
                        if document.get("delivery_error") != detail:
                            document["delivery_error"] = detail
                            document["delivery_blocked_at"] = time.time()
                            _note_blocked(document, detail, screen_hash)
                            _atomic_json(path, document, max_artifact_bytes=max_artifact_bytes)
                        blocked = detail
                        if ordinary_behind:
                            if held_slash is None:
                                held_slash = detail
                            blocked = None
                    break
                assert info is not None
                # While the queue lock was released, a concurrent drain may have
                # claimed or delivered this item; never claim it twice (#1480).
                if not os.path.exists(path):
                    break
                try:
                    document = _load(path, max_artifact_bytes=max_artifact_bytes)
                except AgentDeliveryError:
                    break
                # The copies again on the reloaded item, before the
                # decisive gate: the lock dropped during readiness, so
                # a claim, a filing or a processed record for this very
                # prompt can have landed meanwhile, and existence in
                # inbox/ proves nothing about any of them. A retirement
                # is remembered rather than answered here, as Rust
                # remembers it, so the count below keeps its
                # precedence over the tombstone's reason.
                retired = False
                if _has_duplicate_copies(root, os.path.basename(path)[:-5]):
                    judgment = _judge_pending_copies(
                        root, os.path.basename(path)[:-5], max_artifact_bytes)
                    if judgment.kind == "settled":
                        _count_reclassified(delivered, reclassified, [identifier])
                        break
                    if judgment.kind == "held":
                        if held_duplicate is None:
                            held_duplicate = (identifier, judgment.detail)
                        break
                    retired = judgment.kind == "retired"
                    if judgment.document is not None:
                        document = judgment.document
                # The count comes from that same document, as at the
                # turn: a filing or an edit that landed during the
                # wait may have spent it, and the bound below can't
                # judge a number this drain read before the wait. A
                # count that isn't a count quarantines the raw bytes.
                try:
                    attempts = _delivery_attempts(document, path)
                except AgentDeliveryError as exc:
                    quarantined.append(
                        _quarantine_raw(
                            path, failed, outcome="invalid_message", error=str(exc),
                            max_artifact_bytes=max_artifact_bytes,
                        )
                    )
                    break
                # The retirement the judgment remembered, through the
                # one reading and before the gate, as Rust asks it: a
                # tombstone keeps its own reason and a cancelled copy
                # outranks it, while a deadline alone still meets the
                # gate first below. A retirement that vanished between
                # the judgment and here reads as no reason at all, so
                # the item simply goes on to that gate.
                if retired:
                    aside = _set_aside_reason(
                        root, os.path.basename(path), document)
                    if aside is not None:
                        cancelled.append(_set_aside(
                            root, path, document, aside[0], aside[1],
                            max_artifact_bytes=max_artifact_bytes))
                        break
                # The decisive delivery-order check, under the retaken
                # lock and on the reloaded document. The lock dropped
                # during the readiness wait, so a barrier may have
                # arrived or settled meanwhile, and a concurrent drain
                # may hold one in flight. A held prompt simply ends
                # this item's turn; it was never written back.
                gate = _delivery_order_gate(
                    root, os.path.basename(path)[:-5], document, max_artifact_bytes)
                if gate.kind == "held":
                    if held_order is None:
                        held_order = (identifier, gate.render())
                    break
                if gate.kind == "malformed":
                    _file_invalid_order(path, failed, document, gate.detail,
                                        max_artifact_bytes=max_artifact_bytes)
                    quarantined.append(identifier)
                    break
                # The attempt bound again, on the reloaded count, so a
                # copy that arrived during the wait can't bypass it or
                # stay pending under a result that reads delivered.
                # The gate above has already spoken, so this isn't
                # quite the standing answer: a spent, expired document
                # the gate holds or files malformed here would have
                # expired at its turn.
                bound, detail = _attempt_bound(
                    root, path, failed, document, identifier, attempts,
                    max_attempts, max_artifact_bytes=max_artifact_bytes)
                if bound != "clear":
                    if bound == "filed":
                        quarantined.append(identifier)
                    elif bound == "cancelled":
                        cancelled.append(detail or identifier)
                    else:
                        blocked = detail
                    break
                # Rendered once before the barrier below, so a failure in it leaves the prompt
                # pending, and again right before typing, after the durable writes, so the delay
                # it states is the delay at typing.
                _typed_text(document)
                # The pre-typing transcript evidence, recorded with the barrier
                # below: only a copy above the composer beyond this baseline
                # proves this delivery was taken (#2874/#2875).
                document["transcript_baseline"] = _capture_transcript_baseline(
                    client, info, _typed_text(document))
                # ``inflight`` is a durable at-most-once barrier. Once this rename commits, a
                # crash is treated as possibly submitted. Readiness was already proven above;
                # this transition occurs immediately before pane.run.
                inflight_path = os.path.join(inflight, os.path.basename(path))
                # Rename first: a crash at every later instruction leaves the artifact in the
                # restart-quarantined directory. Updating the inbox file before this rename
                # would leave a small but real restart-resubmission window.
                document["possibly_submitted"] = True
                # A past filing's recipient change never poisons this attempt,
                # including one an older requeue left on the item (#1596).
                document.pop("recipient_changed", None)
                document["delivery_state"] = "inflight"
                document["inflight_at"] = time.time()
                if max_artifact_bytes is not None:
                    _serialized_json(document, max_artifact_bytes)
                _transition(path, inflight_path, max_artifact_bytes=max_artifact_bytes)
                _atomic_json(inflight_path, document, max_artifact_bytes=max_artifact_bytes)
                retained_path = inflight_path
                # Hold the item's claim lock across the unlocked typing below
                # (#1480). Another live holder means it owns the item.
                claim_descriptor = _take_claim_lock(inflight, os.path.basename(path))
                claim_open = claim_descriptor is not None
                if claim_descriptor is None:
                    # A retirement that landed while claimed wins over
                    # the return to inbox (#2022), in the tombstone's
                    # own words where it has any. A deadline alone
                    # doesn't, so the reading is asked only of a
                    # retired item and the rest still go back.
                    aside = (_set_aside_reason(root, os.path.basename(path), document)
                             if _retired(root, os.path.basename(path)) else None)
                    if aside is not None:
                        cancelled.append(_set_aside(
                            root, inflight_path, document, aside[0], aside[1],
                            max_artifact_bytes=max_artifact_bytes))
                    else:
                        _transition(inflight_path, path, max_artifact_bytes=max_artifact_bytes)
                    break
                # The last look before typing, after the inflight
                # move and the claim (#2640, as in Rust): a tombstone
                # or cancelled copy that landed during the readiness
                # wait or the pane yield can leave the inbox item
                # behind, because cancellation could not take
                # delivery then, so existence and a reload prove
                # nothing about retirement. The same reading catches
                # a deadline that passed while the baseline above was
                # being read, which the bound couldn't have seen yet.
                try:
                    aside = _set_aside_reason(
                        root, os.path.basename(path), document)
                except BaseException:
                    # The barrier stays in inflight for recovery to
                    # quarantine, so the claim must not stay with
                    # this process: a held flock would make that
                    # recovery skip it and report a clean empty
                    # result over stuck work.
                    claim_open = False
                    os.close(claim_descriptor)
                    raise
                if aside is not None:
                    try:
                        gone = _set_aside(
                            root, inflight_path, document, aside[0], aside[1],
                            max_artifact_bytes=max_artifact_bytes)
                    finally:
                        claim_open = False
                        os.close(claim_descriptor)
                    _remove_claim_lock(inflight, os.path.basename(path))
                    cancelled.append(gone)
                    break
                try:
                    # Typing runs without the queue lock (#1480); the item is
                    # claimed in inflight under its claim lock.
                    # The outcome is captured and committed under the lock.
                    _release_delivery()
                    delivery_error: BaseException | None = None
                    verified_submission = False
                    delivery_evidence: str | None = None
                    # Confirmed input effects are stamped as they happen
                    # (#2874/#2875): durably on the inflight item, so a crash
                    # mid-typing leaves the evidence, and in memory for the
                    # verdict below. A failed stamp write loses only the
                    # evidence, never the prompt.
                    from agentctl.submission import InputStamps, recording_input

                    def _on_stamp(field: str, when: float) -> None:
                        stamped = dict(document)
                        stamped.update(input_stamps.stamps)
                        try:
                            _atomic_json(
                                inflight_path, stamped,
                                max_artifact_bytes=max_artifact_bytes)
                        except Exception:
                            pass

                    input_stamps = InputStamps(_on_stamp)
                    try:
                        # Typing into a working pane relies on the agent to queue the prompt; one
                        # it never accepts is taken back out of the composer so it stays pending.
                        with (withdrawing_unaccepted() if (accept_working or info.agent == "codex") and info.status == "working"
                              else nullcontext()), recording_input(input_stamps):
                            verified_submission, delivery_evidence = _deliver_one(
                                client, info, _typed_text(document),
                                working_timeout=working_timeout,
                            )
                    except BaseException as error:  # re-dispatched below, under the lock
                        delivery_error = error
                    # The commit is never abandoned at the drain's deadline,
                    # and never waited for under the pane (#2640): a holder
                    # waiting for this pane gets it first, the claim above
                    # keeps the typed item this drain's, and the exact pane
                    # is retaken after delivery for the verdict reads below.
                    try:
                        _retake_delivery(bounded=False)
                    finally:
                        # A failed retake must not leak the claim flock:
                        # the unlocked inflight item is then recovered
                        # as possibly submitted, never left to a dead
                        # owner.  The claim file goes only under a
                        # delivery lock this drain actually retook.
                        claim_open = False
                        os.close(claim_descriptor)
                    _remove_claim_lock(inflight, os.path.basename(path))
                    if isinstance(delivery_error, _NotStaged):
                        staged_error = delivery_error
                        # A retirement, or a deadline that passed while
                        # typing, wins before the blocked passes are
                        # counted, as Rust asks it: counting first filed
                        # a prompt at the permanent bound in the pane's
                        # words where its writer or an operator had
                        # already settled it. Nothing was typed, so the
                        # record goes aside from inflight and the work
                        # behind it goes on.
                        aside = _set_aside_reason(
                            root, os.path.basename(path), document)
                        if aside is not None:
                            cancelled.append(_set_aside(
                                root, inflight_path, document, aside[0], aside[1],
                                max_artifact_bytes=max_artifact_bytes))
                            retained_path = os.path.join(root, "cancelled", os.path.basename(path))
                            break
                        # Nothing reached the composer: undo the at-most-once barrier so the
                        # prompt stays pending. A crash before the rename still quarantines it.
                        blocked = _bounded_error(str(staged_error), max_artifact_bytes)
                        screen_hash = _settled_screen_hash(client, info.pane_id, blocked)
                        if _note_blocked(document, blocked, screen_hash):
                            _file_blocked(
                                root, inflight_path, document, blocked, info.pane_id,
                                attempts, max_artifact_bytes=max_artifact_bytes,
                            )
                            quarantined.append(identifier)
                            blocked = None
                            break
                        document.pop("possibly_submitted", None)
                        document.pop("inflight_at", None)
                        document.pop("delivery_claimed_at", None)
                        document["delivery_state"] = "pending"
                        document["delivery_error"] = blocked
                        document["delivery_blocked_at"] = time.time()
                        _atomic_json(inflight_path, document, max_artifact_bytes=max_artifact_bytes)
                        # Asked again where the count didn't file, which
                        # isn't quite Rust's twice -- Rust asks both
                        # times before it counts a blocked pass, while
                        # this one comes after the settled-screen read
                        # above, so a tombstone or a deadline that
                        # landed in that look still wins over the return
                        # to inbox (#2022) below the bound. At the bound
                        # the filing above has already spoken, in both
                        # editions.
                        aside = _set_aside_reason(
                            root, os.path.basename(path), document)
                        if aside is not None:
                            cancelled.append(_set_aside(
                                root, inflight_path, document, aside[0], aside[1],
                                max_artifact_bytes=max_artifact_bytes))
                            retained_path = os.path.join(root, "cancelled", os.path.basename(path))
                            blocked = None
                        else:
                            _transition(inflight_path, path, max_artifact_bytes=max_artifact_bytes)
                            retained_path = path
                        break
                    elif isinstance(delivery_error, _Misrouted):
                        misroute_error = delivery_error
                        # The wrong program was interrupted and told to ignore the prompt.
                        # Retry from readiness, which re-resolves and re-verifies the
                        # recipient; quarantine once the same message misroutes again.
                        recorded = document.get("misroutes", [])
                        misroutes = list(recorded) if isinstance(recorded, list) else []
                        misroutes.append({
                            "at": time.time(),
                            "error": _bounded_error(str(misroute_error), max_artifact_bytes),
                        })
                        document["misroutes"] = misroutes
                        if len(misroutes) >= MAX_MISROUTES:
                            # The transcript region has the last word before this
                            # misroute filing (#2875), as program-level evidence
                            # only: the pane-level screen proof cannot say which
                            # program took the prompt.
                            proof, _verdict, _evidence = arrival_recheck(
                                client, info, document, probable_misroute=True)
                            if proof:
                                document["transcript_proof"] = proof
                                document["verified_submission"] = True
                                _record_delivery_proof(document, True)
                                document.pop("possibly_submitted", None)
                                document["delivery_state"] = "queued"
                                document["confirmed_at"] = time.time()
                                document["delivery_pane"] = info.pane_id
                                _atomic_json(inflight_path, document, max_artifact_bytes=max_artifact_bytes)
                                _transition_into_processed(root, inflight_path, max_artifact_bytes=max_artifact_bytes)
                                delivered.append(identifier)
                                break
                            attempts += 1
                            document["delivery_attempts"] = attempts
                            document["tui_delivery_attempts"] = attempts
                            document["delivery_error"] = _bounded_error(str(misroute_error), max_artifact_bytes)
                            document["probable_misroute"] = True
                            document["delivery_failed_at"] = time.time()
                            _record_reach(
                                document, REACHED_PROVEN_NOT,
                                f"it reached another program instead of the target in pane "
                                f"{info.pane_id}, {MAX_MISROUTES} times, and was countermanded "
                                f"each time: {str(misroute_error)[:300]}",
                                info.pane_id,
                                reached_other=_fresh_peer_in(str(misroute_error)),
                                typing_began=True,
                            )
                            _atomic_json(inflight_path, document, max_artifact_bytes=max_artifact_bytes)
                            failed_path = _transition_into_failed(
                                root, inflight_path, max_artifact_bytes=max_artifact_bytes)
                            retained_path = failed_path
                            _failed_metadata(
                                failed_path, outcome="possibly_submitted", error=str(misroute_error),
                                max_artifact_bytes=max_artifact_bytes,
                            )
                            quarantined.append(identifier)
                            break
                        document.pop("possibly_submitted", None)
                        document.pop("inflight_at", None)
                        document.pop("delivery_claimed_at", None)
                        document["delivery_state"] = "pending"
                        document["delivery_error"] = _bounded_error(str(misroute_error), max_artifact_bytes)
                        _atomic_json(inflight_path, document, max_artifact_bytes=max_artifact_bytes)
                        # A retirement, or a deadline that passed, while
                        # typing wins over
                        # the return to inbox (#2022).
                        aside = _set_aside_reason(
                            root, os.path.basename(path), document)
                        if aside is not None:
                            cancelled.append(_set_aside(
                                root, inflight_path, document, aside[0], aside[1],
                                max_artifact_bytes=max_artifact_bytes))
                            retained_path = os.path.join(root, "cancelled", os.path.basename(path))
                            break
                        _transition(inflight_path, path, max_artifact_bytes=max_artifact_bytes)
                        retained_path = path
                        # The retry does not consume an attempt: the misroute count bounds it.
                        continue
                    elif isinstance(delivery_error, _PossiblySubmitted):
                        submitted_error = delivery_error
                        # The confirmed input stamps join the record the
                        # verdict weighs and the filing keeps (#2874/#2875).
                        for field in _WRITTEN_STAMPS:
                            if field in input_stamps.stamps:
                                document[field] = input_stamps.stamps[field]
                        # The transcript region has the last word before the
                        # filing (#2875); a probable misroute is decided by
                        # program-level evidence alone.
                        proof, verdict, evidence = arrival_recheck(
                            client, info, document, probable_misroute=submitted_error.misroute,
                            screen_proof_allowed=not submitted_error.recipient_changed)
                        if proof:
                            document["transcript_proof"] = proof
                            document["verified_submission"] = True
                            _record_delivery_proof(document, True)
                            document.pop("possibly_submitted", None)
                            for field in ("paste_tracking", "inflight_from",
                                          "paste_started_at", "delivery_claimed_at",
                                          *_WRITTEN_STAMPS):
                                document.pop(field, None)
                            document["delivery_state"] = "queued"
                            document["confirmed_at"] = time.time()
                            document["delivery_pane"] = info.pane_id
                            _atomic_json(inflight_path, document, max_artifact_bytes=max_artifact_bytes)
                            _transition_into_processed(root, inflight_path, max_artifact_bytes=max_artifact_bytes)
                            delivered.append(identifier)
                            break
                        attempts += 1
                        document["delivery_attempts"] = attempts
                        document["tui_delivery_attempts"] = attempts
                        document["delivery_error"] = _bounded_error(str(submitted_error), max_artifact_bytes)
                        document["possibly_submitted"] = True
                        if submitted_error.misroute:
                            document["probable_misroute"] = True
                        if submitted_error.recipient_changed:
                            # Durable, not only this drain's memory (#1596
                            # readback-composer-raw-clients): the next drain
                            # must not verify the replacement's copy. Distinct
                            # from probable_misroute, which proves non-arrival.
                            document["recipient_changed"] = True
                        document["delivery_failed_at"] = time.time()
                        verdict, evidence, other = _reached_pane(
                            client, info, _typed_text(document), document,
                            str(submitted_error),
                            probable_misroute=submitted_error.misroute,
                            recipient_changed=submitted_error.recipient_changed,
                        )
                        _record_reach(
                            document, verdict, evidence, info.pane_id,
                            reached_other=other, typing_began=True,
                        )
                        for field in ("paste_tracking", "inflight_from", "paste_started_at",
                                      "delivery_claimed_at"):
                            document.pop(field, None)
                        _atomic_json(inflight_path, document, max_artifact_bytes=max_artifact_bytes)
                        failed_path = _transition_into_failed(
                            root, inflight_path, max_artifact_bytes=max_artifact_bytes)
                        retained_path = failed_path
                        _failed_metadata(
                            failed_path, outcome="possibly_submitted", error=str(submitted_error),
                            max_artifact_bytes=max_artifact_bytes,
                        )
                        quarantined.append(identifier)
                        break
                    elif delivery_error is None:
                        document.pop("delivery_claimed_at", None)
                        # The proof, or its absence, stays in the record for a
                        # reader that was not this drainer (#2615
                        # chat-receipt-reaction-missing); a stale stamp never
                        # survives an unproven delivery.
                        if verified_submission:
                            document["verified_submission"] = True
                        else:
                            document.pop("verified_submission", None)
                        _record_delivery_proof(document, verified_submission, delivery_evidence)
                        document["delivery_state"] = "processed"
                        document["confirmed_at"] = time.time()
                        document["delivery_pane"] = info.pane_id
                        _atomic_json(inflight_path, document, max_artifact_bytes=max_artifact_bytes)
                        _transition_into_processed(root, inflight_path, max_artifact_bytes=max_artifact_bytes)
                        delivered.append(identifier)
                        break
                    else:
                        raise delivery_error
                except _ArtifactTooLarge as exc:
                    if claim_open:
                        os.close(claim_descriptor)
                    raise AgentPossiblySubmitted(
                        _bounded_error(
                            f"message {identifier} may have been submitted before its delivery record "
                            f"could be saved: {exc}; retained at {retained_path}; automatic resubmission is unsafe",
                            max_artifact_bytes,
                        ),
                        message_id=identifier, artifact=retained_path,
                    ) from exc
                except BaseException:
                    if claim_open:
                        # The claim must not stay with this process
                        # where anything claimed raises, or recovery
                        # skips the barrier and the next drain reports
                        # a clean empty result over it.
                        os.close(claim_descriptor)
                    raise
            if blocked is not None:
                break
    finally:
        if target_lock is not None:
            target_lock.close()
        _release_delivery()
        if delivery_outer:
            _release_flock(descriptor, False)
        os.close(descriptor)
    pending = tuple(dict.fromkeys(
        name[:-5] for name in sorted(os.listdir(inbox)) if name.endswith(".json")))
    if blocked is None and held_slash is not None and pending:
        blocked = held_slash
    # Name the first duplicate hold still pending, whatever else
    # blocked, and ahead of the gate below, as the Rust edition
    # orders the clauses: ordinary work passing it hasn't delivered
    # the queue, and claiming delivered with that copy pending would
    # hide the one prompt an operator has to answer. A limit, a
    # deadline or a refusing pane can stop this drain before the held
    # prompt's turn, so the selected paths are asked once more, as
    # Rust asks them and as the gate rescan below already does --
    # up to ``stop_after``, when one bounded it, because the work
    # behind a start's brief wasn't this drain's to report. The
    # rescan only reads, so a torn set behind the refusal neither
    # errors this drain nor hides the holds behind it.
    duplicate = (held_duplicate if held_duplicate is not None
                 and held_duplicate[0] in pending else None)
    if duplicate is None:
        for path in pending_paths:
            identifier = os.path.basename(path)[:-5]
            if identifier in pending:
                detail = _pending_duplicate_hold(
                    root, identifier, max_artifact_bytes)
                if detail is not None:
                    duplicate = (identifier, detail)
                    break
            if identifier == stop_after:
                break
    if duplicate is not None:
        if blocked is None:
            blocked = duplicate[1]
        elif "held by duplicate queue copies" not in blocked:
            blocked = f"{blocked}; {duplicate[1]}"
    # Name the gate too. A drain the pane refused at the barrier
    # never visited the prompts behind it, so the standing queue is
    # asked once more about the prompts this drain meant to take --
    # up to ``stop_after``, when one bounded it, because the teaching
    # behind a start's brief wasn't this drain's work. A slash block
    # already named keeps its place and gains the gate behind it.
    held = held_order if held_order is not None and held_order[0] in pending else None
    if held is None:
        for path in pending_paths:
            identifier = os.path.basename(path)[:-5]
            if identifier in pending:
                standing: dict[str, object] | None
                try:
                    standing = _load(path, max_artifact_bytes=max_artifact_bytes)
                except (AgentDeliveryError, OSError):
                    standing = None
                if standing is not None:
                    found = _delivery_order_gate(root, identifier, standing, max_artifact_bytes)
                    if found.kind == "held":
                        held = (identifier, found.render())
                        break
            if identifier == stop_after:
                break
    if held is not None:
        if blocked is None:
            blocked = held[1]
        elif "held by delivery order" not in blocked:
            blocked = f"{blocked}; {held[1]}"
    outcome = "pending" if blocked is not None else ("possibly_submitted" if quarantined else "delivered")
    return QueueResult("", tuple(delivered), tuple(quarantined), pending, blocked, outcome,
                       cancelled=tuple(cancelled), reclassified=tuple(reclassified))


def send(
    client: HerdrClient, target: Target, root: str, text: str, *, message_id: str | None = None,
    **kwargs: object,
) -> QueueResult:
    """Durably enqueue one ordinary prompt, drain its bound FIFO, and return confirmed delivery."""
    return _send_kind(client, target, root, text, send_kind="ordinary",
                      message_id=message_id, **kwargs)


def _send_kind(
    client: HerdrClient, target: Target, root: str, text: str, *, send_kind: str,
    message_id: str | None = None, **kwargs: object,
) -> QueueResult:
    """`send` for a prompt an internal producer has classified. A
    `send_kind` smuggled in `kwargs` collides with the explicit one
    and refuses, so callers of the public wrappers can't forge one."""
    supersede_key = kwargs.pop("supersede_key", None)
    if supersede_key is not None and not isinstance(supersede_key, str):
        raise AgentDeliveryError("supersede_key must be a string or None")
    atomic_policy = kwargs.pop("atomic_policy", None)
    if atomic_policy is not None and not isinstance(atomic_policy, AtomicWritePolicy):
        raise AgentDeliveryError("atomic_policy must be an AtomicWritePolicy or None")
    with atomic_write_policy(atomic_policy):
        return _send(client, target, root, text, message_id=message_id,
                     send_kind=send_kind, supersede_key=supersede_key,
                     atomic_policy=_ACTIVE_ATOMIC_POLICY.get(), **kwargs)


def _send(
    client: HerdrClient, target: Target, root: str, text: str, *, message_id: str | None,
    send_kind: str, supersede_key: str | None = None,
    atomic_policy: AtomicWritePolicy | None, **kwargs: object,
) -> QueueResult:

    max_artifact_bytes = kwargs.pop("max_artifact_bytes", None)
    if max_artifact_bytes is not None and not isinstance(max_artifact_bytes, int):
        raise AgentDeliveryError("max_artifact_bytes must be a positive integer or None")
    max_artifact_bytes = _effective_artifact_limit(max_artifact_bytes)
    allow_legacy_workspace_binding = kwargs.pop(
        "allow_legacy_workspace_binding", False
    )
    if not isinstance(allow_legacy_workspace_binding, bool):
        raise AgentDeliveryError("allow_legacy_workspace_binding must be boolean")
    deadline = kwargs.pop("deadline", None)
    if deadline is not None and not isinstance(deadline, (int, float)):
        raise AgentDeliveryError("deadline must be a number of seconds or None")
    deadline_end = None if deadline is None else time.monotonic() + float(deadline)
    recipient_agent = kwargs.pop("recipient_agent", None)
    recipient_token = kwargs.pop("recipient_token", None)
    sender_agent = kwargs.pop("sender_agent", None)
    delivery_order = kwargs.pop("delivery_order", None)
    if delivery_order is not None and not isinstance(
            delivery_order, (DeliveryBarrier, DeliveryAfter)):
        raise AgentDeliveryError("delivery_order must be a DeliveryBarrier or DeliveryAfter")
    no_derived_sender = kwargs.pop("no_derived_sender", False)
    if not isinstance(no_derived_sender, bool):
        raise AgentDeliveryError("no_derived_sender must be boolean")
    _bind_queue(
        root, target, max_artifact_bytes=max_artifact_bytes,
        allow_legacy_workspace_binding=allow_legacy_workspace_binding,
    )
    # Generated identifiers are collision-resistant and the no-replace inbox create is atomic.
    # Do not wait behind a long-running drain merely to persist a new prompt; the subsequent drain
    # and terminal-artifact inspection resolve any cross-sender consumption safely.
    # A caller-selected ID can move out of inbox while another caller is checking
    # it. Serialize that check with delivery, so the same ID cannot be recreated.
    # A send naming an existing explicit id answers that id's definite state
    # and types nothing new (#2874).
    if message_id is not None:
        existing = existing_id(root, message_id, max_artifact_bytes=max_artifact_bytes)
        if existing is not None:
            return _answer_existing_id(
                client, target, root, message_id, existing,
                drain_kwargs={
                    "max_artifact_bytes": max_artifact_bytes,
                    "atomic_policy": atomic_policy,
                    "allow_legacy_workspace_binding": allow_legacy_workspace_binding,
                    "deadline": None if deadline_end is None else max(
                        0.0, deadline_end - time.monotonic()),
                    **kwargs,
                },
                max_artifact_bytes=max_artifact_bytes,
            )
    superseded: list[str] = []
    enqueue_kwargs: dict[str, object] = {}
    if supersede_key is not None:
        enqueue_kwargs = {"supersede_key": supersede_key, "superseded_out": superseded}
    try:
        identifier = _enqueue(
            root, text, message_id=message_id,
            serialize=message_id is not None or supersede_key is not None
            or delivery_order is not None,
            send_kind=send_kind,
            max_artifact_bytes=max_artifact_bytes,
            deadline_end=deadline_end,
            recipient_agent=recipient_agent, recipient_token=recipient_token,  # type: ignore[arg-type]
            sender_agent=sender_agent,  # type: ignore[arg-type]
            delivery_order=delivery_order, no_derived_sender=no_derived_sender,
            **enqueue_kwargs,  # type: ignore[arg-type]
        )
    except AgentDeliveryError as exc:
        # A deadline that ended the enqueue's lock wait (#2036): whether a copy
        # already queues under this id is read from the queue itself (#2874),
        # so this ending is never safe to retry while one does.
        if message_id is not None and deadline_end is not None and time.monotonic() >= deadline_end:
            raise AgentPending(
                _bounded_error(
                    f"send gave up at its deadline waiting to queue the prompt: {exc}; "
                    "the queued item (if any) is intact and was not duplicated",
                    max_artifact_bytes,
                ),
                message_id=message_id, artifact=root,
                still_queued=id_still_queued(root, message_id),
            ) from exc
        if message_id is not None:
            existing = existing_id(root, message_id, max_artifact_bytes=max_artifact_bytes)
            if existing is not None:
                return _answer_existing_id(
                    client, target, root, message_id, existing,
                    drain_kwargs={
                        "max_artifact_bytes": max_artifact_bytes,
                        "atomic_policy": atomic_policy,
                        "allow_legacy_workspace_binding": allow_legacy_workspace_binding,
                        "deadline": None if deadline_end is None else max(
                            0.0, deadline_end - time.monotonic()),
                        **kwargs,
                    },
                    max_artifact_bytes=max_artifact_bytes,
                )
        raise
    try:
        result = drain(client, target, root, max_artifact_bytes=max_artifact_bytes,
                       atomic_policy=atomic_policy,
                       allow_legacy_workspace_binding=allow_legacy_workspace_binding,
                       deadline=None if deadline_end is None else max(
                           0.0, deadline_end - time.monotonic()),
                       **kwargs)  # type: ignore[arg-type]
    except AgentDeliveryError:
        # The drain failed before judging this prompt: its own state decides,
        # so a prompt still queued is reported queued (#2874).
        if id_still_queued(root, identifier):
            raise AgentPending(
                _bounded_error(
                    f"message {identifier} remains pending: the drain failed before typing it",
                    max_artifact_bytes,
                ),
                message_id=identifier,
                artifact=os.path.join(root, "inbox", f"{identifier}.json"),
                still_queued=True,
            )
        raise
    if superseded:
        result = QueueResult(
            message_id=result.message_id, delivered=result.delivered,
            quarantined=result.quarantined, pending=result.pending,
            blocked=result.blocked, outcome=result.outcome,
            superseded=tuple(superseded), cancelled=result.cancelled,
            unknown=result.unknown, reclassified=result.reclassified,
        )
    return _send_outcome(root, identifier, result, max_artifact_bytes=max_artifact_bytes)


def drain_queued(
    client: HerdrClient, target: Target, root: str, identifier: str, **kwargs: object,
) -> QueueResult:
    """Drain up to one already-queued prompt and judge that prompt alone.

    The slash start's half of the pair: both items stand durable
    before anything drains, and this stops after the brief, so the
    start's timing and outcome stay what they were -- a brief left
    pending still fails it, with the teaching beside it for a later
    drain to type in order.
    """
    max_artifact_bytes = kwargs.get("max_artifact_bytes")
    result = drain(client, target, root, stop_after=identifier, **kwargs)  # type: ignore[arg-type]
    return _send_outcome(
        root, identifier, result,
        max_artifact_bytes=max_artifact_bytes if isinstance(max_artifact_bytes, int) else None)


def _answer_existing_id(
    client: HerdrClient, target: Target, root: str, message_id: str,
    existing: tuple[str, dict[str, object] | None, str], *,
    drain_kwargs: dict[str, object], max_artifact_bytes: int | None,
) -> QueueResult:
    """Answer a send naming an existing explicit id (#2874): its definite state,
    typing nothing new. Pending drains its one queued copy; a failed filing is
    rechecked and requeued under the same id only on proven non-arrival."""
    state, document, filing = existing
    if state == "delivered":
        _settle_processed_copies(root, message_id, max_artifact_bytes)
        return QueueResult(message_id, (message_id,), (), (), None, "delivered")
    if state == "pending":
        result = drain(client, target, root, **drain_kwargs)  # type: ignore[arg-type]
        return _send_outcome(root, message_id, result, max_artifact_bytes=max_artifact_bytes)
    if state == "inflight":
        raise AgentPending(
            f"message {message_id} is already in flight: a drain is typing it now; "
            "nothing new was queued",
            message_id=message_id,
            artifact=os.path.join(root, "inflight", f"{message_id}.json"),
            still_queued=True,
        )
    if state == "cancelled" and document is not None:
        raise AgentDeliveryError(
            f"message {message_id} was set aside untyped "
            f"({document.get('cancel_reason')}: {document.get('cancel_detail')}); "
            f"it is retained under {root}/cancelled and nothing new was queued"
        )
    assert document is not None
    if "raw_slash" in document:
        # #2838: leave the filing exactly as the Rust edition wrote it --
        # no recheck verdict is recorded over it here.
        raise AgentPossiblySubmitted(
            _bounded_error(
                f"message {message_id} is a raw_slash command filed failed; only the "
                "Rust edition may recheck or requeue it, so its filing stands and "
                "nothing new was queued or typed",
                max_artifact_bytes,
            ),
            message_id=message_id,
            artifact=filing,
        )
    try:
        info = resolve_target(client, target)
    except (AgentDeliveryError, HerdrUnavailable):
        raise _failed_existing_error(
            filing, message_id, document,
            (REACHED_UNPROVEN,
             "the target could not be resolved to recheck arrival, so the filing "
             "stands unrequeued"),
            max_artifact_bytes)
    proof, verdict, evidence = arrival_recheck(client, info, document)
    if proof:
        reclassify_failed_delivered(
            root, message_id, filing, proof, info.pane_id, max_artifact_bytes=max_artifact_bytes)
        return QueueResult(message_id, (message_id,), (), (), None, "delivered")
    if verdict == REACHED_PROVEN_NOT:
        requeue_failed_id(root, message_id, filing, max_artifact_bytes=max_artifact_bytes)
        result = drain(client, target, root, **drain_kwargs)  # type: ignore[arg-type]
        return _send_outcome(root, message_id, result, max_artifact_bytes=max_artifact_bytes)
    if reached_target_of(document) != verdict:
        updated = dict(document)
        _record_reach(updated, verdict, evidence, info.pane_id,
                      reached_other=_fresh_peer_in(str(document.get("delivery_error") or "")),
                      typing_began=True, legacy=_is_legacy_reach(document))
        # The merged record lands on the canonical copy and the
        # duplicates it absorbed go, so a later look can't read an
        # archive's older verdict back in.
        _atomic_json(filing, updated, max_artifact_bytes=max_artifact_bytes)
        for copy in _failed_filings_for(root, message_id, max_artifact_bytes):
            if copy.path != filing:
                _remove_queue_copy(copy.path)
    raise _failed_existing_error(
        filing, message_id, document, (verdict, evidence), max_artifact_bytes)


def _failed_existing_error(
    filing: str, message_id: str, document: dict[str, object],
    recheck: tuple[str, str] | None, max_artifact_bytes: int | None,
) -> AgentPossiblySubmitted:
    """The error answering a same-id resend of a filing that stays filed (#2874)."""
    detail = str(document.get("delivery_error") or "unknown delivery failure")
    verdict: str | None
    if recheck is not None:
        verdict, evidence = recheck
    else:
        verdict = reached_target_of(document)
        evidence = str(document.get("reached_pane_evidence") or "")
    decisions = {
        REACHED_PROVEN: (
            "it reached the target pane, so it was not requeued: sending it again "
            "would duplicate it"
        ),
        REACHED_PROVEN_NOT: "it never reached the target pane",
        REACHED_UNPROVEN: (
            "whether it reached the target pane is unproven, so it was not requeued: "
            "resend under this same id to recheck, never under a new id"
        ),
    }
    decision = decisions.get(verdict or "", (
        "this filing records no reach verdict, so it was not requeued: resend under "
        "this same id to recheck, never under a new id"
    ))
    return AgentPossiblySubmitted(
        _bounded_error(
            f"message {message_id} was already filed failed: {detail}; {decision}"
            + (f" ({evidence})" if evidence else "")
            + f"; it is retained under {os.path.dirname(filing)} and nothing new was typed",
            max_artifact_bytes,
        ),
        message_id=message_id,
        artifact=filing,
    )


def _send_outcome(
    root: str, identifier: str, result: QueueResult, *,
    max_artifact_bytes: int | None,
) -> QueueResult:
    """How a send's own prompt came out of the drain that produced ``result``."""
    filename = f"{identifier}.json"
    # A prompt the drain itself set aside, or one a cancel reached
    # while it ran, in the Rust edition's words: an existing-id check
    # answers a cancelled copy before the drain, but nothing before
    # this look can see either race, and both used to read as a
    # prompt that disappeared without a terminal artifact.
    cancelled_path = os.path.join(root, "cancelled", filename)
    if identifier in result.cancelled or os.path.lexists(cancelled_path):
        reason = "cancelled"
        try:
            cancelled_document = _load(
                cancelled_path, max_artifact_bytes=max_artifact_bytes)
        except AgentDeliveryError:
            cancelled_document = None
        if cancelled_document is not None:
            recorded_reason = cancelled_document.get("cancel_reason")
            recorded_detail = cancelled_document.get("cancel_detail")
            reason = (
                f"{recorded_reason if isinstance(recorded_reason, str) else 'cancelled'}: "
                f"{recorded_detail if isinstance(recorded_detail, str) else ''}")
        raise AgentDeliveryError(_bounded_error(
            f"message {identifier} was set aside untyped ({reason}); "
            f"it is retained under {root}/cancelled", max_artifact_bytes))
    failed_path = os.path.join(root, "failed", filename)
    if identifier in result.quarantined or os.path.lexists(failed_path):
        detail = "unknown delivery failure"
        try:
            failed_document = _load(failed_path, max_artifact_bytes=max_artifact_bytes)
            recorded = failed_document.get("delivery_error")
            if isinstance(recorded, str):
                detail = _bounded_error(recorded, max_artifact_bytes)
        except AgentDeliveryError:
            pass
        raise AgentPossiblySubmitted(
            _bounded_error(
                f"message {identifier} has an ambiguous outcome after one injection: {detail}; "
                f"it is retained under {root}/failed",
                max_artifact_bytes,
            ),
            message_id=identifier,
            artifact=failed_path,
        )
    inflight_path = os.path.join(root, "inflight", filename)
    if os.path.lexists(inflight_path):
        raise AgentPossiblySubmitted(
            _bounded_error(
                f"message {identifier} remains behind the durable inflight barrier; "
                "automatic resubmission is unsafe",
                max_artifact_bytes,
            ),
            message_id=identifier,
            artifact=inflight_path,
        )
    inbox_path = os.path.join(root, "inbox", filename)
    if identifier in result.pending or os.path.lexists(inbox_path):
        raise AgentPending(
            _bounded_error(
                f"message {identifier} remains pending without consuming a retry attempt: {result.blocked}",
                max_artifact_bytes,
            ),
            message_id=identifier,
            artifact=inbox_path,
            result=result,
        )
    processed_path = os.path.join(root, "processed", filename)
    if identifier in result.delivered or os.path.lexists(processed_path):
        delivered = result.delivered
        if identifier not in delivered:
            delivered = (*delivered, identifier)
        return QueueResult(
            identifier,
            delivered,
            result.quarantined,
            result.pending,
            result.blocked,
            "delivered",
            superseded=result.superseded,
            cancelled=result.cancelled,
            unknown=result.unknown,
            reclassified=result.reclassified,
        )
    raise AgentDeliveryError(
        _bounded_error(f"message {identifier} disappeared without a durable terminal artifact", max_artifact_bytes)
    )


def status(
    client: HerdrClient, target: Target, root: str, *,
    allow_legacy_workspace_binding: bool = False,
    resolved: AgentPaneInfo | None = None,
) -> dict[str, object]:
    """Read validated live-agent and queue state without creating or changing queue files.

    `resolved` is the caller's own resolve of `target`, for a probe that
    already resolved it (#2573 agentctl-list-fast): resolving twice per
    agent doubled the per-agent Herdr calls. The binding validation
    still runs here, before the pre-resolved pane info is used.
    """

    _validate_existing_queue(root)
    _validate_existing_binding(
        root, target,
        allow_legacy_workspace_binding=allow_legacy_workspace_binding,
    )
    info = resolved if resolved is not None else resolve_target(client, target)
    inbox, inflight, _processed, failed = _dirs(root)

    def identifiers(path: str) -> list[str]:
        if not os.path.lexists(path):
            return []
        _validate_private_directory(path, "queue state directory")
        return sorted(name[:-5] for name in os.listdir(path) if name.endswith(".json"))

    # Pending is every item a drain may still type, in either inbox lane
    # (#1775 (b)): an inbox.v2/ item is pending, not invisible.
    pending_ids = sorted(set(identifiers(inbox)) | set(identifiers(os.path.join(root, "inbox.v2"))))
    result: dict[str, object] = {
        "pane_id": info.pane_id, "agent": info.agent, "agent_status": info.status,
        "session_agent": info.session_agent, "session_value": info.session_value,
        "workspace_id": info.workspace_id, "cwd": info.cwd,
        "pending": pending_ids,
        "inflight": identifiers(inflight),
        "failed": identifiers(failed),
    }
    # #1372: the oldest pending chat prompt's age, for other senders' caps
    # (Rust parity: `oldest_pending_chat_age_seconds`).
    # #1479: the same for the oldest pending prompt of any kind.
    oldest_chat: int | None = None
    oldest_any: int | None = None
    if os.path.lexists(inbox):
        for identifier in pending_ids:
            try:
                document = _read_queue_json(
                    os.path.join(inbox, f"{identifier}.json"),
                    "queued prompt", require_private=True)
            except (AgentDeliveryError, OSError):
                continue
            if not isinstance(document, dict):
                continue
            value = document.get("queued_at")
            if isinstance(value, (int, float)) and not isinstance(value, bool):
                queued_any = int(max(0.0, float(value)) * 1000)
                oldest_any = queued_any if oldest_any is None else min(oldest_any, queued_any)
            if not _is_owner_prompt(identifier, document):
                continue
            if isinstance(value, (int, float)) and not isinstance(value, bool):
                queued = int(max(0.0, float(value)) * 1000)
                oldest_chat = queued if oldest_chat is None else min(oldest_chat, queued)
    if oldest_chat is not None:
        result["oldest_pending_chat_queued_at_millis"] = oldest_chat
        result["oldest_pending_chat_age_seconds"] = max(
            0, int(time.time() * 1000) - oldest_chat) // 1000
    if oldest_any is not None:
        result["oldest_pending_queued_at_millis"] = oldest_any
        result["oldest_pending_age_seconds"] = max(
            0, int(time.time() * 1000) - oldest_any) // 1000
    if info.reported_status is not None:
        result["herdr_agent_status"] = info.reported_status
    # The head-of-line block a working pane makes of an idle-gated slash
    # (#3180), from the live pane and the queue order rather than a
    # drain's memory: the first slash with ordinary prompts behind it,
    # which a drain passes, and the reason a drain left when one has.
    if info.status == "working" and os.path.lexists(inbox):
        waiting: list[tuple[str, str, dict[str, object]]] = []
        for path in _delivery_ordered(sorted(
            (os.path.join(inbox, name) for name in os.listdir(inbox) if name.endswith(".json")),
            key=lambda path: _queue_order(path, None),
        )):
            try:
                document = _load(path)
            except (AgentDeliveryError, OSError):
                continue
            filename_id = os.path.basename(path)[:-5]
            waiting.append((filename_id, str(document.get("id", filename_id)), document))
        for at, (filename_id, identifier, document) in enumerate(waiting):
            command = _slash_command(document)
            if command is None:
                continue
            # A slash a barrier holds isn't the head of anything.
            if _delivery_order_gate(root, filename_id, document).kind != "eligible":
                continue
            behind = sum(1 for _, _, later in waiting[at + 1:] if _ordinary_queued(later))
            if not behind or (document.get("raw") is True
                              and _is_owner_prompt(identifier, document)):
                continue
            recorded = document.get("delivery_error")
            result["head_of_line_block"] = {
                "message_id": identifier,
                "command": command,
                "ordinary_behind": behind,
                "reason": (recorded if isinstance(recorded, str)
                           and HEAD_OF_LINE_SLASH_HELD in recorded else
                           f"{HEAD_OF_LINE_SLASH_HELD}: slash command {identifier} "
                           f"({command}) waits for an idle pane; ordinary prompts "
                           "behind it pass it"),
            }
            break
    return result


def _append_pacing_row(directory: str, file: str, row: dict[str, object]) -> None:
    """Append one body-free pacing row; bookkeeping never holds a prompt."""
    try:
        os.makedirs(directory, mode=0o700, exist_ok=True)
        descriptor = os.open(os.path.join(directory, file), os.O_CREAT | os.O_APPEND | os.O_WRONLY, 0o600)
        try:
            os.write(descriptor, (json.dumps(row, separators=(",", ":")) + "\n").encode())
        finally:
            os.close(descriptor)
    except OSError:
        pass


def _append_pacing_telemetry(directory: str, row: dict[str, object], now: float) -> None:
    """Append telemetry to its UTC day file and prune past 90 days (#3131).

    The Rust writer owns the same layout: ``pacing-telemetry/<day>.jsonl``
    in a directory of its own, a torn last line closed off first, and
    day files older than the retention removed. Best effort, as every
    pacing row is.
    """
    import datetime
    try:
        root = os.path.join(directory, "pacing-telemetry")
        os.makedirs(root, mode=0o700, exist_ok=True)
        day = int(now // 86_400)
        date = datetime.date(1970, 1, 1) + datetime.timedelta(days=day)
        path = os.path.join(root, f"{date.isoformat()}.jsonl")
        descriptor = os.open(path, os.O_CREAT | os.O_APPEND | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        try:
            prefix = ""
            if os.fstat(descriptor).st_size:
                os.lseek(descriptor, -1, os.SEEK_END)
                if os.read(descriptor, 1) != b"\n":
                    prefix = "\n"
            os.write(descriptor, (prefix + json.dumps(row, separators=(",", ":")) + "\n").encode())
        finally:
            os.close(descriptor)
        for name in os.listdir(root):
            try:
                file_day = (datetime.date.fromisoformat(name.removesuffix(".jsonl"))
                            - datetime.date(1970, 1, 1)).days
            except ValueError:
                continue
            if name.endswith(".jsonl") and file_day < day - 90:
                os.unlink(os.path.join(root, name))
    except OSError:
        pass


def _pacing_sender(document: dict[str, object]) -> str:
    """The stamped sender, else the header sender, else ``owner``."""
    sender = document.get("sender_agent")
    if isinstance(sender, str) and sender.strip():
        return sender
    text = document.get("text")
    if isinstance(text, str) and text.splitlines():
        from agentctl import sender_header
        header = sender_header.parse(text.splitlines()[0].strip())
        if header is not None and header.sender.strip():
            return header.sender
    return "owner"


def _pacing_due(identifier: str, document: dict[str, object],
                processed: list[dict[str, object]], now: float, *,
                budget: int = 12, state_dir: str | None = None,
                recipient: str | None = None, recipient_idle: bool = False) -> bool:
    """Whether pacing lets this prompt go now (#3131 library judgment; no Python watcher enables it).

    Owner provenance and stranded recovery always pass. The budget
    counts owner deliveries alone, and reminders and telemetry go
    under the watcher state directory the digest reads, never a
    queue root; with no such directory, or no registered recipient
    that ``is_agent_name`` accepts, spacing still applies and nothing
    is written. A pane target's ``session_agent`` is the harness
    kind, never the lane.
    """
    from agentctl import registry_layout  # that module imports this one
    if recipient is None or not registry_layout.is_agent_name(recipient):
        state_dir = None
    if "stranded_at" in document or DELIVERY_ORDER in document:
        # Delivery recovery, not a new interruption, and agentctl's
        # own ordering work: both pass and spend no budget. Spacing a
        # notice behind its orientation would hold the whole queue
        # for the spacing, since the barrier holds everything else.
        return True
    if _is_owner_prompt(identifier, document):
        if state_dir is not None:
            sender = _pacing_sender(document)
            _append_pacing_telemetry(state_dir,
                               {"message_id": identifier, "queued_at": document.get("queued_at"), "sender": sender, "recipient": recipient, "tier": "owner",
                                "due": True, "delayed": False, "at": now}, now)
            spent = len([done for done in processed
                        if isinstance(done.get("confirmed_at"), (int, float))
                        and 0.0 <= now - float(done["confirmed_at"]) < 3600.0  # type: ignore[arg-type]
                        and _is_owner_prompt(str(done.get("id", "")), done)])
            if spent + 1 > budget:
                _append_pacing_row(state_dir, "pacing-reminders.jsonl",
                                   {"sender": sender, "recipient": recipient,
                                    "spent": spent + 1, "budget": budget, "at": now})
        return True
    tier = document.get("pacing_tier")
    blocker = tier == "blocker" and bool(str(document.get("pacing_reason", "")).strip())
    spacing, cooldown = (15.0, 15.0) if blocker else (45.0, 30.0)
    sender_value = document.get("sender_agent")
    confirmed = [float(done["confirmed_at"]) for done in processed  # type: ignore[arg-type]
                 if isinstance(done.get("confirmed_at"), (int, float))]
    from_sender = [float(done["confirmed_at"]) for done in processed  # type: ignore[arg-type]
                   if isinstance(done.get("confirmed_at"), (int, float))
                   and sender_value is not None and done.get("sender_agent") == sender_value]
    since_value = document.get("pacing_owed_since", document.get("queued_at"))
    since = (float(since_value) if isinstance(since_value, (int, float))
             and not isinstance(since_value, bool) else now)
    gate = None
    if tier == "status":
        # Tier0: idle only, one quiet minute, 30-minute cap (#3131).
        if recipient_idle and now >= since + 1800.0:
            gate = "cap"
        elif recipient_idle and (not confirmed or now - max(confirmed) >= 60.0):
            gate = "quiet"
        due = gate is not None and (not confirmed or now - max(confirmed) >= 45.0)
    else:
        # Deadlines order eligible work; they never waive spacing.
        due = ((not confirmed or now - max(confirmed) >= spacing) and
               (not from_sender or now - max(from_sender) >= cooldown))
    if state_dir is not None:
        _append_pacing_telemetry(state_dir,
                           {"message_id": identifier, "queued_at": document.get("queued_at"), "sender": sender_value, "recipient": recipient,
                            "tier": "status" if tier == "status" else "blocker" if blocker else "update",
                            "due": due, "delayed": not due, "gate": gate, "at": now}, now)
    return due


def _is_owner_prompt(identifier: str, document: dict[str, object]) -> bool:
    """Whether a queued prompt came from the owner (Rust `owner_prompt` parity)."""
    if "raw_slash" in document:
        return False
    # A definition request carries a chat request id without holding
    # the owner's place in the queue (#3454).
    if document.get("send_kind") == "system-request":
        return False

    def is_request(value: object) -> bool:
        if not isinstance(value, str) or not value.startswith("chat-"):
            return False
        key = value[5:]
        return len(key) == 64 and all(c in "0123456789abcdef" for c in key)

    if is_request(identifier) or is_request(document.get("id")):
        return True
    text = document.get("text")
    if isinstance(text, str) and text:
        from agentctl import sender_header
        header = sender_header.parse(text.splitlines()[0] if text.splitlines() else "")
        if header is not None and header.sender.startswith("human@"):
            return True
    # The enqueue's stamp, for a brief whose hand-written header no
    # longer stands on the first line. Whoever could stamp human@
    # could already write it into the brief, so this grants no new
    # standing; it only keeps the standing the brief had.
    sender = document.get("sender_agent")
    return isinstance(sender, str) and sender.startswith("human@")


def read(client: HerdrClient, target: Target, *, lines: int = 500) -> str:
    """Read recent terminal output from a validated interactive-agent target."""

    info = resolve_target(client, target)
    text = client.read(info.pane_id, source="recent-unwrapped", lines=lines)
    return text if text else client.read(info.pane_id, source="recent", lines=lines)
