#!/usr/bin/env python3
"""The sampler's counting core, with submission deliberately absent (#3163).

This module ingests gate spool entries through the translator, selects by
the frozen cohort's rules, and keeps one durable record per distinct head.
It can't submit anything: there's no client, no farmd call, and no credit,
because the counting rules deserved fixture tests before a process existed
that could spend somebody else's CPU.

Three distinctions carry the honesty of the denominators. A local unknown
is an exclusion that doesn't consume its head, while a shadow unknown is a
drop in the stratum that sampled it. An eligible green nobody selected is
neither a pair nor a drop. Backlog expiry drops greens first and reds last,
since dropping by age samples quiet periods and expires exactly the
incident clusters worth measuring.
"""

from __future__ import annotations

import fcntl
import hashlib
import importlib.util
import json
import os
import sys
from collections import Counter
from collections.abc import Mapping
from dataclasses import asdict, dataclass
from pathlib import Path
from types import ModuleType

SCHEMA = "agent-utils-validate-sampler/v1"
REDS = ("named-failure", "failure-naming-no-step", "unmeasured", "preflight-refusal", "rerun")


def _sibling(name: str) -> ModuleType:
    key = f"agent_utils_{name}"
    if key not in sys.modules:
        path = Path(__file__).with_name(f"{name}.py")
        spec = importlib.util.spec_from_file_location(key, path)
        assert spec is not None and spec.loader is not None
        module = importlib.util.module_from_spec(spec)
        sys.modules[key] = module
        spec.loader.exec_module(module)
    return sys.modules[key]


def _process_starttime(pid: int) -> str | None:
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()[19]
    except (OSError, IndexError):
        return None


def _dict(value: object) -> dict[str, object]:
    return dict(value) if isinstance(value, Mapping) else {}


def _strings(value: object) -> list[str]:
    return [x for x in value if isinstance(x, str)] if isinstance(value, list) else []


@dataclass(frozen=True)
class Cohort:
    """The frozen rules one batch of pairs is judged under."""

    cohort_id: str
    allowlist_id: str
    normalisation_id: str
    narrow_green_fraction: float = 0.25
    broad_step_threshold: int = 100
    backlog_limit: int = 200

    def selects_narrow_green(self, head_sha: str) -> bool:
        digest = hashlib.sha256(
            f"{self.cohort_id}\0{head_sha}".encode()).digest()
        return int.from_bytes(digest[:8], "big") / 2**64 < self.narrow_green_fraction


def _bound_receipt(entry: Mapping[str, object], local: Mapping[str, object],
                   module: ModuleType) -> bool:
    """The receipt is this entry's receipt, hashed and agreeing on identity."""
    if local.get("schema") != module.SCHEMA or local.get("venue") != "local":
        return False
    if local.get("credit_class") != "none":
        return False
    body = {k: v for k, v in local.items() if k != "receipt_sha256"}
    if local.get("receipt_sha256") != module._canonical_hash(body):
        return False
    identity, row = _dict(local.get("identity")), _dict(entry.get("ledger_row"))
    entry_identity = _dict(entry.get("identity"))
    return (
        identity.get("run_id") == entry.get("run_id")
        and identity.get("head_sha") == entry_identity.get("head_sha")
        and identity.get("tree_at_start") == entry_identity.get("tree_at_start")
        and local.get("kind") == entry.get("kind")
        and local.get("verdict") == row.get("verdict")
        and local.get("exit_code") == row.get("exit_code")
        and identity.get("base_ref_sha") == entry_identity.get("base_ref_sha")
        and identity.get("merge_base_sha") == entry_identity.get("merge_base_sha")
        and identity.get("tree_at_end") == entry_identity.get("tree_at_end")
        and local.get("failed_steps") == _strings(row.get("failed_steps"))
        and local.get("incomplete_steps") == _strings(row.get("incomplete_steps"))
        and local.get("preflight_steps") == row.get("preflight_steps")
        and local.get("plan") == entry.get("plan"))


def stratum(entry: Mapping[str, object], request: Mapping[str, object],
            cohort: Cohort) -> str:
    row = _dict(entry.get("ledger_row"))
    # Every branch validates its verdict. An early return that doesn't is
    # how an unknown shape becomes a stratum by accident.
    if entry.get("kind") not in ("gate", "exclusive-rerun", "preflight-refused"):
        raise ValueError(f"kind {entry.get('kind')!r} has no stratum")
    if entry.get("kind") == "preflight-refused":
        if row.get("verdict") != "fail" or not _strings(row.get("failed_steps")):
            raise ValueError("a refusal without named checks has no stratum")
        return "preflight-refusal"
    if entry.get("kind") == "exclusive-rerun":
        if row.get("verdict") not in ("pass", "fail", "partial"):
            raise ValueError("a rerun without a terminal verdict has no stratum")
        return "rerun"
    if _strings(row.get("incomplete_steps")) or row.get("exit_code") == 3:
        if row.get("verdict") not in ("fail", "partial"):
            raise ValueError("unmeasured work without a terminal verdict has no stratum")
        return "unmeasured"
    if row.get("verdict") == "fail":
        return "named-failure" if _strings(row.get("failed_steps")) else "failure-naming-no-step"
    if row.get("verdict") not in ("pass", "partial") or row.get("exit_code") != 0:
        raise ValueError(f"verdict {row.get('verdict')!r} has no stratum")
    plan = _dict(request.get("plan"))
    phases = _dict(plan.get("phases"))
    steps = len(_strings(phases.get("main"))) + len(_strings(phases.get("gate_exclusive")))
    broad = plan.get("all_contract") is True or steps >= cohort.broad_step_threshold
    return "broad-green" if broad else "narrow-green"


class SamplerState:
    """Durable selection state under one lock, replaced atomically."""

    def __init__(self, root: Path, cohort: Cohort, *, lease: bool = True) -> None:
        self.root = root
        self.cohort = cohort
        root.mkdir(parents=True, exist_ok=True, mode=0o700)
        root.chmod(0o700)
        self._lease: Path | None = None
        self._lease_token: str | None = None
        if lease:
            self._acquire_lease()
        try:
            # Freeze the cohort before any selection can happen under it.
            self._update(lambda state: None)
        except BaseException:
            self.close()
            raise

    def _acquire_lease(self) -> None:
        # Recovery itself runs under the state lock, so two recoverers
        # can't interleave renaming and creating into two owners.
        with (self.root / ".lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self._acquire_lease_locked()

    def _acquire_lease_locked(self) -> None:
        """One sampler per state root. A stale lease needs proof its owner
        died; age alone isn't proof, since a sampler may be slow."""
        path = self.root / "lease.json"
        for _attempt in range(2):
            try:
                fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
            except FileExistsError:
                try:
                    owner = json.loads(path.read_text(encoding="utf-8"))
                    pid = int(owner["pid"])
                    os.kill(pid, 0)
                    if owner.get("starttime") not in (None, _process_starttime(pid)):
                        raise ProcessLookupError(pid)
                except ProcessLookupError:
                    # Rename the exact stale file away first. Two recoverers
                    # unlinking by name could each delete the other's fresh
                    # lease and both believe they owned the root.
                    stale = self.root / f".lease-stale.{os.getpid()}"
                    try:
                        os.rename(path, stale)
                    except FileNotFoundError:
                        continue
                    try:
                        moved = json.loads(stale.read_text(encoding="utf-8"))
                    except (OSError, json.JSONDecodeError):
                        moved = {}
                    if moved.get("pid") != pid:
                        os.rename(stale, path)
                        raise ValueError("sampler lease changed during recovery")
                    stale.unlink(missing_ok=True)
                    continue
                except (OSError, ValueError, KeyError, TypeError, json.JSONDecodeError) as e:
                    raise ValueError(f"sampler lease can't be proved stale: {e}") from e
                raise ValueError(f"sampler state is leased by pid {pid}")
            with os.fdopen(fd, "w") as handle:
                self._lease_token = hashlib.sha256(os.urandom(16)).hexdigest()
                json.dump({"pid": os.getpid(), "cohort_id": self.cohort.cohort_id,
                           "token": self._lease_token,
                           "starttime": _process_starttime(os.getpid())}, handle)
            self._lease = path
            return
        raise ValueError("sampler lease raced its own recovery")

    def close(self) -> None:
        if self._lease is not None:
            try:
                owner = json.loads(self._lease.read_text())
                if owner.get("pid") == os.getpid() and owner.get("token") == self._lease_token:
                    self._lease.unlink(missing_ok=True)
            except (OSError, json.JSONDecodeError, AttributeError):
                pass
            self._lease = None

    def __enter__(self) -> SamplerState:
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    def _load(self) -> dict[str, object]:
        path = self.root / "state.json"
        if not path.exists():
            return {"schema": SCHEMA, "cohort_id": self.cohort.cohort_id,
                    "cohort": asdict(self.cohort),
                    "heads": {}, "exclusions": {}, "seen_runs": []}
        try:
            state: object = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeError, json.JSONDecodeError) as error:
            # Corrupt state is evidence about a bad week. Resetting it
            # would restart the cohort with the denominators gone.
            raise ValueError(f"sampler state is corrupt and preserved: {error}") from error
        if not isinstance(state, dict) or state.get("schema") != SCHEMA:
            raise ValueError("sampler state has an unknown schema and is preserved")
        heads, exclusions, seen = (state.get("heads"), state.get("exclusions"),
                                   state.get("seen_runs"))
        if (not isinstance(heads, dict) or not isinstance(exclusions, dict)
                or not isinstance(seen, list)
                or any(not isinstance(r, dict) for r in heads.values())
                or any(not isinstance(x, str) for x in seen)):
            raise ValueError("sampler state has the wrong shape and is preserved")
        if state.get("cohort") != asdict(self.cohort):
            raise ValueError("the cohort is frozen; these rules aren't the ones it froze")
        return state

    def _save(self, state: Mapping[str, object]) -> None:
        temporary = self.root / f".state.{os.getpid()}.tmp"
        temporary.write_text(json.dumps(state, sort_keys=True) + "\n", encoding="utf-8")
        temporary.chmod(0o600)
        os.replace(temporary, self.root / "state.json")

    def _update(self, change: object) -> object:
        with (self.root / ".lock").open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            if self._lease is not None:
                # The fence: a sampler whose lease was recovered can't keep
                # writing through a lock it can still take.
                try:
                    owner = json.loads(self._lease.read_text(encoding="utf-8"))
                except (OSError, json.JSONDecodeError) as error:
                    raise ValueError(f"sampler lease is gone: {error}") from error
                if owner.get("token") != self._lease_token:
                    raise ValueError("sampler lease belongs to another owner now")
            state = self._load()
            result = change(state)  # type: ignore[operator]
            self._save(state)
            return result

    def ingest(self, entry: Mapping[str, object]) -> str:
        """One spool entry: excluded, selected, unsampled, or a repeat."""
        translator = _sibling("validate_request")
        receipt = _sibling("validate_receipt")

        def apply(state: dict[str, object]) -> str:
            run_id = entry.get("run_id")
            seen = _strings(state.get("seen_runs"))
            if isinstance(run_id, str) and run_id in seen:
                return "repeat"
            if isinstance(run_id, str):
                state["seen_runs"] = [*seen, run_id]
            heads = _dict(state.get("heads"))
            exclusions = Counter(_dict(state.get("exclusions")))
            row = _dict(entry.get("ledger_row"))
            local = entry.get("receipt")
            reason: str | None = None
            request: dict[str, object] | None = None
            if row.get("verdict") in ("aborted", "invalid"):
                reason = f"local-{row.get('verdict')}"
            elif not isinstance(local, Mapping) or not _bound_receipt(entry, local, receipt):
                reason = "unbound-receipt"
            elif receipt._nameless(local) == "unknown":
                reason = "local-unknown"
            else:
                try:
                    request = translator.translate(entry)
                except translator.Refusal as refusal:
                    reason = refusal.reason
            head = str(_dict(entry.get("identity")).get("head_sha") or "")
            if reason is not None or request is None:
                # A local exclusion doesn't consume its head. The first
                # eligible request still wins, even when this came first.
                exclusions[reason or "unknown"] += 1
                state["exclusions"] = dict(exclusions)
                return "excluded"
            if head in heads:
                _dict(heads[head]).setdefault("repeats", [])
                repeats = _dict(heads[head]).get("repeats")
                if isinstance(repeats, list):
                    repeats.append(run_id)
                state["heads"] = heads
                return "repeat"
            try:
                kind = stratum(entry, request, self.cohort)
            except ValueError:
                exclusions["unknown-verdict"] += 1
                state["exclusions"] = dict(exclusions)
                return "excluded"
            selected = kind != "narrow-green" or self.cohort.selects_narrow_green(head)
            heads[head] = {
                "head_sha": head,
                "run_id": run_id,
                "stratum": kind,
                "state": "sampled" if selected else "unsampled-green",
                "request": request if selected else None,
                "local_receipt": dict(local) if isinstance(local, Mapping) else None,
                "repeats": [],
                "sequence": len(heads),
            }
            state["heads"] = heads
            self._expire(state)
            return str(_dict(_dict(state.get("heads")).get(head)).get("state"))

        return str(self._update(apply))

    def _expire(self, state: dict[str, object]) -> None:
        heads = _dict(state.get("heads"))
        queued = [r for r in heads.values()
                  if isinstance(r, Mapping) and r.get("state") == "sampled"]
        excess = len(queued) - self.cohort.backlog_limit
        if excess <= 0:
            return
        # Greens first, reds last, oldest inside each class.
        queued.sort(key=lambda r: (str(r.get("stratum")) in REDS,
                                   int(str(r.get("sequence", 0)))))
        for record in queued[:excess]:
            record["state"] = "dropped"  # type: ignore[index]
            record["drop_cause"] = "backlog-expiry"  # type: ignore[index]

    def record_shadow(self, head_sha: str, *, outcome: str,
                      receipt: Mapping[str, object] | None = None,
                      cause: str | None = None) -> str:
        """Close a sampled head as paired or dropped, never as an exclusion."""
        def apply(state: dict[str, object]) -> str:
            heads = _dict(state.get("heads"))
            record = _dict(heads.get(head_sha))
            if not record or record.get("state") != "sampled":
                raise ValueError(f"head {head_sha} isn't sampled")
            if outcome == "unknown":
                record["state"] = "dropped"
                record["drop_cause"] = cause or "shadow-unknown"
            elif outcome == "dropped":
                record["state"] = "dropped"
                record["drop_cause"] = cause or "infrastructure"
            elif outcome == "paired":
                comparator = _sibling("validate_receipt")
                comparison = comparator.compare_receipts(
                    _dict(record.get("local_receipt")), dict(receipt or {}),
                    cohort=self.cohort.cohort_id, allowlist_id=self.cohort.allowlist_id,
                    normalisation_id=self.cohort.normalisation_id)
                record["comparison"] = comparison
                judged = {"agree", "loose_candidate", "discordant",
                          "discordant_safe", "measured_more"}
                if comparison.get("outcome") in judged:
                    record["state"] = "paired"
                else:
                    # A blocker, unknown, invalid, or declined comparison
                    # isn't a pair. It drops in the stratum that sampled it.
                    record["state"] = "dropped"
                    record["drop_cause"] = f"comparison-{comparison.get('outcome')}"
            else:
                raise ValueError(f"unknown shadow outcome {outcome!r}")
            heads[head_sha] = record
            state["heads"] = heads
            return str(record["state"])

        return str(self._update(apply))

    def report(self) -> dict[str, object]:
        state = self._load()
        heads = [_dict(r) for r in _dict(state.get("heads")).values()]
        by_stratum: dict[str, Counter[str]] = {}
        for record in heads:
            by_stratum.setdefault(str(record.get("stratum")), Counter())[
                str(record.get("state"))] += 1
        return {
            "cohort_id": self.cohort.cohort_id,
            "heads": len(heads),
            "by_stratum": {k: dict(v) for k, v in sorted(by_stratum.items())},
            "exclusions": _dict(state.get("exclusions")),
            "drops": dict(Counter(str(r.get("drop_cause")) for r in heads
                                  if r.get("state") == "dropped")),
            "comparisons_by_stratum": {
                kind: dict(Counter(
                    str(_dict(r.get("comparison")).get("outcome"))
                    for r in heads if r.get("stratum") == kind and r.get("comparison")))
                for kind in sorted({str(r.get("stratum")) for r in heads})},
        }
