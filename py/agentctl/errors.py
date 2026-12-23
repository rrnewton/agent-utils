"""Stable failure outcomes for persistent agent control."""
from __future__ import annotations

from dataclasses import dataclass
from typing import TYPE_CHECKING, Literal, TypeVar

if TYPE_CHECKING:
    from agentctl.agent import QueueResult

EXIT_UNAVAILABLE = 69
EXIT_BUSY = 75
EXIT_TIMEOUT = 76


@dataclass(frozen=True)
class RecoveryAction:
    """Recovery authority captured at the refusal, never from a later record."""

    command: Literal["doctor", "stop", "rename", "move", "revive", "retire-dead-adoption", "retire-dead-native"]
    name: str | None = None
    token: str | None = None
    rename_to: str | None = None
    record_sha256: str | None = None
    #: Preserve the caller's --keep-slot assertion in the printed retry (#3000).
    keep_slot: bool = False


class AgentCtlError(Exception):
    """Base exception for session, adapter, and delivery failures."""
    exit_code = 1
    recovery_action: RecoveryAction | None = None
    stop_reason: str | None = None


_Error = TypeVar("_Error", bound=AgentCtlError)


def _with_recovery(
    error: _Error, action: RecoveryAction, *, stop_reason: str | None = None,
) -> _Error:
    """Annotate an existing failure without changing its class or exit status."""
    error.recovery_action = action
    error.stop_reason = stop_reason
    return error


# Kept for extracted library callers while internal imports migrate.
HerdrRunError = AgentCtlError


class HerdrUnavailable(AgentCtlError):
    """The Herdr transport or a verified target cannot be reached."""
    exit_code = EXIT_UNAVAILABLE


class AgentDeliveryError(AgentCtlError):
    """Input could not be delivered under the required identity and state."""
    exit_code = EXIT_BUSY


class AgentRefused(AgentDeliveryError):
    """A guard refused the command before anything changed (exit 1,
    not busy: retrying unchanged refuses again)."""
    exit_code = 1


class InputExpectationFailed(HerdrUnavailable):
    """Herdr refused input because the pane no longer held the expected terminal; nothing was written."""


class RecipientChanged(HerdrUnavailable):
    """The pane stopped holding the verified recipient before an input effect."""


class MisrouteRecovered(AgentDeliveryError):
    """Input reached the wrong program, which was interrupted and told to ignore it.

    The message itself was not delivered to its recipient and may be retried.
    """


class ProbableMisroute(AgentDeliveryError):
    """Input was written, then the pane failed its recipient check: it may have reached another program."""


class AgentPending(AgentDeliveryError):
    """Nothing was injected; the durable prompt stays queued unless ``still_queued`` is false.

    A prompt still queued is typed by a later drain, so a resend under a new id would deliver it
    twice: :func:`safe_to_retry` is true only when nothing was queued (#2874
    agentctl-send-pending-no-recipient)."""

    exit_code = EXIT_BUSY

    def __init__(self, message: str, *, message_id: str, artifact: str,
                 still_queued: bool = True, result: QueueResult | None = None) -> None:
        super().__init__(message)
        self.message_id = message_id
        self.artifact = artifact
        self.outcome = "pending"
        self.still_queued = still_queued
        #: What the drain that left this prompt pending settled, when one
        #: ran. A managed send probes again with a plain drain, and without
        #: this its first attempt's superseded list and earlier deliveries
        #: would vanish from the answer (#3412
        #: agentctl-muse-settings-notice). Internal: the command's JSON
        #: carries the pending outcome, not this.
        self.result = result


def safe_to_retry(exc: AgentDeliveryError) -> bool:
    """Whether repeating the same send is known to be safe: nothing typed and nothing queued."""
    return isinstance(exc, AgentPending) and not exc.still_queued


def still_queued(exc: AgentDeliveryError) -> bool:
    """Whether the prompt of a typed send outcome is still queued for a later drain."""
    return isinstance(exc, AgentPending) and exc.still_queued


def resend_decision(exc: AgentDeliveryError) -> str:
    """The resend decision for a typed send outcome, in words a sender acts on."""
    if isinstance(exc, AgentPending):
        if exc.still_queued:
            return ("do not resend: it is still queued and a later drain types it; follow it "
                    "with the receipt command")
        return "resend: nothing was queued or typed"
    return ("do not resend blindly: it may have been typed; the receipt command says whether "
            "it reached the pane")


def launch_failure_class(message: str) -> str:
    """One fixed label for a launch failure, safe beside an environment.

    A record whose launch carried caller or profile environment omits
    the raw error, because a terminal host may echo a value back. The
    omission used to take the reason with it, so a later reader saw
    only ``launch_failed`` (#3087 muse-identity-launch-failed). This
    returns one of the fixed labels below, chosen by agentctl's own
    phrases, and never any part of ``message``.
    """
    classes = (
        ("waiting: hooks trust", ("waiting: hooks trust",)),
        ("workspace trust prompt", ("trust prompt", "waiting for human attention")),
        ("readiness timeout", (
            "did not reach a verified idle composer",
            "did not reach an idle screen",
            "did not reach a recognisable composer",
            "startup timeout", "did not return to a wrkslots-boxed shell",
            "did not return to its shell prompt")),
        ("process exited", ("exited during startup", "died during startup")),
        ("native session identity", (
            "native session", "native conversation",
            "expected exactly one live pane for session")),
        ("process identity", (
            "foreground process", "identity changed",
            "multiple matching custom harness processes", "custom process",
            "no slot relay program", "not running behind the slot relay",
            "relayed harness process changed")),
        ("pane or workspace identity", (
            "refusing pane", "workspace identity", "another workspace",
            "pane_not_found", "no longer owns its recorded pane",
            "is already registered as", "different pane identity",
            "expected exact pane")),
        ("executable", ("executable", "ELF image", "needs its runtime")),
        ("terminal host unavailable", (
            "pane process-info", "pane read", "pane get", "pane run",
            "herdr returned", "Herdr response", "cannot invoke Herdr",
            "control command timed out", "server_unavailable",
            "tab create", "workspace list", "workspace get")),
    )
    for label, phrases in classes:
        if any(phrase in message for phrase in phrases):
            return label
    return "other launch failure"


class AgentPossiblySubmitted(AgentDeliveryError):
    """Injection may have succeeded; automatic retry could duplicate a turn."""

    exit_code = EXIT_TIMEOUT

    def __init__(self, message: str, *, message_id: str, artifact: str) -> None:
        super().__init__(message)
        self.message_id = message_id
        self.artifact = artifact
        self.outcome = "possibly_submitted"
