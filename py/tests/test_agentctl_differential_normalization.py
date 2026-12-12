"""dead_native_recovery digests compare by shape across edition roots (#3000).

Each edition's status hashes its own record, so the token marker and the
raw-record digest -- standing alone and inside the printed command -- can
never agree. The keys, note and the rest of the command still must.
"""
from __future__ import annotations

import copy
import sys
from collections.abc import Callable
from pathlib import Path
from typing import cast

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "cross"))

from agentctl_differential import _normalize  # noqa: E402


def _status(token: str, digest: str, *, keep_slot: bool = True) -> dict[str, object]:
    command = (
        "agentctl --registry=<ROOT>/registry --herdr-bin=<ROOT>/fake-herdr "
        f"stop worker --retire-dead-native --expected-token=sha256:{token} "
        f"--expected-record-sha256={digest}"
    )
    return {
        "name": "worker", "agent_status": "unknown", "created_at": 1.5,
        "token": f"sha256:{token}",
        "dead_native_recovery": {
            "expected_token": f"sha256:{token}",
            "expected_record_sha256": digest,
            "command": command + (" --keep-slot" if keep_slot else ""),
            "note": "succeeds only when Herdr reports the agent gone",
        },
    }


def _recovery(value: object) -> dict[str, object]:
    assert isinstance(value, dict)
    return cast("dict[str, object]", value["dead_native_recovery"])


def test_run_specific_digests_agree_and_the_shape_is_kept() -> None:
    python = _normalize(_status("b5bb1fa76f9b", "9e7c" * 16))
    rust = _normalize(_status("fe2a608241bc", "9f5f" * 16))
    assert python == rust
    assert _recovery(python) == {
        "expected_token": "sha256:<TOKEN>",
        "expected_record_sha256": "<RECORD_SHA256>",
        "command": (
            "agentctl --registry=<ROOT>/registry --herdr-bin=<ROOT>/fake-herdr "
            "stop worker --retire-dead-native --expected-token=sha256:<TOKEN> "
            "--expected-record-sha256=<RECORD_SHA256> --keep-slot"
        ),
        "note": "succeeds only when Herdr reports the agent gone",
    }
    # The space spelling of the flag canonicalizes the same way, separator kept.
    spaced = _status("b5bb1fa76f9b", "9e7c" * 16)
    recovery = _recovery(spaced)
    recovery["command"] = str(recovery["command"]).replace(
        "--expected-record-sha256=", "--expected-record-sha256 ")
    assert "--expected-record-sha256 <RECORD_SHA256> --keep-slot" in str(
        _recovery(_normalize(spaced))["command"])


def test_a_real_disagreement_still_diverges() -> None:
    base = _status("b5bb1fa76f9b", "9e7c" * 16)
    assert _normalize(base) != _normalize(_status("fe2a608241bc", "9f5f" * 16,
                                                  keep_slot=False))
    mutations: tuple[Callable[[dict[str, object]], object], ...] = (
        lambda recovery: recovery.update(note="closes the pane"),
        lambda recovery: recovery.pop("expected_record_sha256"),
        lambda recovery: recovery.update(
            command=str(recovery["command"]).replace("stop worker", "stop other")),
        # Malformed digests are not shape: 63 hex, uppercase and 65 hex stay exact.
        lambda recovery: recovery.update(expected_record_sha256=("9e7c" * 16)[:63]),
        lambda recovery: recovery.update(expected_record_sha256="A" * 64),
        lambda recovery: recovery.update(
            command=str(recovery["command"]).replace("9e7c" * 16, "9e7c" * 16 + "a")),
    )
    for mutate in mutations:
        changed = copy.deepcopy(base)
        mutate(_recovery(changed))
        assert _normalize(changed) != _normalize(base), changed


def test_a_plain_record_sha256_stays_exact() -> None:
    # The retirement cases assert record_sha256 against their own digest
    # after _json, so only expected_record_sha256 is canonicalized.
    assert _normalize({"record_sha256": "9e7c" * 16, "other": "9e7c" * 16}) == {
        "record_sha256": "9e7c" * 16, "other": "9e7c" * 16}


def test_probe_error_quote_style_is_not_a_semantic_blanket() -> None:
    # Pre-existing, not #3000: the editions quote a name in a native
    # identity diagnostic differently ('muse' vs "muse"), and the raw
    # DIVERGENCE print showed it beside the digest. Only that quote
    # style canonicalizes; the message itself is compared exactly.
    python = {"probe_error": "custom harness 'muse' is not the foreground process"}
    rust = {"probe_error": 'custom harness "muse" is not the foreground process'}
    assert _normalize(python) == _normalize(rust)
    other = {"probe_error": 'custom harness "codex" is not the foreground process'}
    assert _normalize(other) != _normalize(python)
    gone = {"probe_error": 'custom harness "muse" is gone'}
    assert _normalize(gone) != _normalize(python)
