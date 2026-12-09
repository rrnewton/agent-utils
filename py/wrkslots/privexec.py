"""One policy at every place wrkslots runs sudo (#2685 wrkslots-tests-reach-real-sudo).

wrkslots runs sudo in production (privileged census, validation exclusion,
image mounts, unit-proof teardown, slice limits, the sandbox's root helper).
Some sites run ``/usr/bin/sudo`` by absolute path, so a refusing ``sudo`` placed
first on PATH does not stop them, and a plain test run reached real root that
way. So every site asks this module, immediately before it would run sudo:

* ``WRKSLOTS_TEST_NO_SUDO=1`` marks a test run. The test conftests set it at
  import, so every subprocess inherits it. Production never sets it, so
  production behaviour is unchanged.
* While it is set, every sudo site refuses BEFORE it runs anything, unless
  ``WRKSLOTS_ALLOW_ROOT_TESTS=1`` opts in. That is the only opt-in, and the
  marker makes no exception for a mapped user namespace.
* A refusal is recorded, when ``WRKSLOTS_TEST_SUDO_CANARY_LOG`` names a file,
  as one JSON line ``{site, argv, test, pid}``. The conftest fails the test
  session when that file is not empty, naming every entry.
"""

# The other edition (rs/wrkslotsd/src/privexec.rs) applies the same policy in the
# same words, and its binary inherits the marker from the tests that run it.

from __future__ import annotations

import json
import os
import shlex
import sys
from collections.abc import Mapping, Sequence

NO_SUDO_ENV = "WRKSLOTS_TEST_NO_SUDO"
ALLOW_ENV = "WRKSLOTS_ALLOW_ROOT_TESTS"
CANARY_ENV = "WRKSLOTS_TEST_SUDO_CANARY_LOG"

#: How many argv elements a refusal and a canary line show.
_ARGV_SHOWN = 12


class Refused(RuntimeError):
    """A sudo exec refused by the test-run policy (for sites with no error type of their own)."""


def refusal(
    argv: Sequence[str],
    site: str,
    environ: Mapping[str, str] | None = None,
    *,
    record: bool = True,
) -> str | None:
    """The refusal for running ``argv`` (a sudo command) at ``site``, or None to proceed.

    Refuses only in a test run (``WRKSLOTS_TEST_NO_SUDO=1``) without the
    ``WRKSLOTS_ALLOW_ROOT_TESTS=1`` opt-in. A refusal is also recorded in the
    canary log. The caller raises its own error type with the returned text.

    ``record=False`` is for availability probes (``sudo_available``):
    asking the policy and backing off is the compliant behaviour the
    guard exists to force, so a probe refusal is not a canary entry.
    Execution sites keep the default and record.
    """

    env = os.environ if environ is None else environ
    if env.get(NO_SUDO_ENV) != "1" or env.get(ALLOW_ENV) == "1":
        return None
    shown = list(argv[:_ARGV_SHOWN])
    more = len(argv) - len(shown)
    command = shlex.join(shown) + (f" ... ({more} more)" if more > 0 else "")
    if record:
        _record(shown, site, env)
    return (
        f"privileged-exec-refused: {site} would run sudo ({command}) inside a test run "
        f"({NO_SUDO_ENV}=1); state: nothing ran. remedy: root tests run only where the "
        f"owner allows it, with {ALLOW_ENV}=1"
    )


def runs_sudo(argv: Sequence[str]) -> bool:
    """Whether any word of ``argv`` runs sudo (its file name is ``sudo``): a
    privileged command may be wrapped (systemd-run on a coordinator box)."""

    return any(os.path.basename(str(word)) == "sudo" for word in argv)


def refusal_if_sudo(
    argv: Sequence[str], site: str, environ: Mapping[str, str] | None = None
) -> str | None:
    """``refusal`` for an exec point that runs any command: only a sudo command asks."""

    return refusal(argv, site, environ) if runs_sudo(argv) else None


def check(argv: Sequence[str], site: str) -> None:
    """Raise Refused when the policy refuses ``argv`` at ``site``."""

    text = refusal(argv, site)
    if text is not None:
        raise Refused(text)


def _record(argv: Sequence[str], site: str, env: Mapping[str, str]) -> None:
    path = env.get(CANARY_ENV)
    if not path:
        return
    line = json.dumps(
        {
            "site": site,
            "argv": list(argv),
            "test": env.get("PYTEST_CURRENT_TEST"),
            "pid": os.getpid(),
        },
        sort_keys=True,
    )
    try:
        descriptor = os.open(
            path, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_CLOEXEC, 0o600
        )
        try:
            os.write(descriptor, (line + "\n").encode("utf-8"))
        finally:
            os.close(descriptor)
    except OSError as exc:
        # The refusal itself still stands; say that the session's record of it is lost.
        print(
            f"wrkslots: WARNING: the sudo canary log {path} cannot be written: {exc}",
            file=sys.stderr,
        )
