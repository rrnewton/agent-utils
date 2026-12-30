"""The farm portal's view of the whole fleet, read through the `farmd` binary.

`farmd fleet --state DIR` reads the server's own records, so the portal needs no
admin token. Replies are kept for a few seconds: any number of open pages then
costs the farm one read.
"""
from __future__ import annotations

import json
import logging
import re
import subprocess
import threading
import time
from collections.abc import Callable
from pathlib import Path
from typing import Optional, cast

LOGGER = logging.getLogger("farm_portal")
WORKER_RE = re.compile(r"[a-zA-Z0-9_-][a-zA-Z0-9._-]{0,127}")
CATEGORIES = ("ci", "benchmark", "training", "selfplay", "build", "other")
WINDOWS = ("1h", "6h", "24h", "7d")
CACHE_SECS = 10.0
COMMAND_TIMEOUT_SECS = 20
DEFAULT_PAGE_SIZE = 25
MAX_PAGE_SIZE = 100
MAX_CACHED = 64

Reply = dict[str, object]


class FleetError(Exception):
    """A fleet request that can't be answered, with the HTTP status to use."""

    def __init__(self, status: int, message: str) -> None:
        super().__init__(message)
        self.status = status


def _query_int(query: dict[str, list[str]], name: str, default: int, top: int) -> int:
    raw = query.get(name, [str(default)])[-1]
    if not re.fullmatch(r"[0-9]{1,9}", raw) or not 1 <= int(raw) <= top:
        raise FleetError(400, f"{name} must be a whole number from 1 to {top}.")
    return int(raw)


class FleetReader:
    """Answers the `/api/fleet/*` routes."""

    def __init__(
        self,
        farmd_bin: Path,
        state_dir: Path,
        clock: Callable[[], float] = time.monotonic,
    ) -> None:
        self._command = [str(farmd_bin), "fleet"]
        self._state = str(state_dir)
        self._clock = clock
        self._lock = threading.Lock()
        self._cache: dict[tuple[str, ...], tuple[float, Reply]] = {}

    def _read(self, *args: str) -> Reply:
        # One lock for the read as well, so a burst of page loads waits for a
        # single farmd process rather than starting one each.
        with self._lock:
            now = self._clock()
            held = self._cache.get(args)
            if held is not None and now - held[0] < CACHE_SECS:
                return held[1]
            reply = self._run(args)
            self._cache = {k: v for k, v in self._cache.items() if now - v[0] < CACHE_SECS}
            if len(self._cache) < MAX_CACHED:
                self._cache[args] = (self._clock(), reply)
            return reply

    def _run(self, args: tuple[str, ...]) -> Reply:
        try:
            proc = subprocess.run(
                [*self._command, *args, "--state", self._state],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
                timeout=COMMAND_TIMEOUT_SECS,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            LOGGER.error("farmd fleet %s: %s", " ".join(args), exc)
            raise FleetError(502, "The farm server's records could not be read.") from exc
        if proc.returncode != 0:
            LOGGER.error(
                "farmd fleet %s: exit=%d stderr=%s",
                " ".join(args),
                proc.returncode,
                proc.stderr.decode("utf-8", errors="replace").strip()[:500],
            )
            raise FleetError(502, "The farm server's records could not be read.")
        try:
            reply: object = json.loads(proc.stdout)
        except ValueError as exc:
            raise FleetError(502, "farmd fleet did not answer in JSON.") from exc
        if not isinstance(reply, dict):
            raise FleetError(502, "farmd fleet did not answer with an object.")
        return cast(Reply, reply)

    def answer(self, route: str, query: dict[str, list[str]]) -> Optional[Reply]:
        """The reply for `/api/fleet/<route>`, or None when there is no such route."""
        if route == "machines":
            return self._read("machines")
        if route == "worker":
            worker_id = query.get("id", [""])[-1]
            if not WORKER_RE.fullmatch(worker_id):
                raise FleetError(400, "A worker ID is required.")
            fleet = self._read("now")
            for worker in self._rows(fleet):
                if worker.get("id") == worker_id:
                    return worker
            raise FleetError(404, "This worker is no longer registered.")
        if route == "workers":
            return self._workers(query)
        if route not in ("load", "jobs"):
            return None
        window = query.get("window", ["24h"])[-1]
        if window not in WINDOWS:
            raise FleetError(400, "window must be 1h, 6h, 24h or 7d.")
        args = [route, "--window", window]
        category = query.get("category", [""])[-1]
        if route == "jobs" and category:
            if category not in CATEGORIES:
                raise FleetError(400, "category must be one of " + ", ".join(CATEGORIES) + ".")
            args += ["--category", category]
        return self._read(*args)

    @staticmethod
    def _rows(fleet: Reply) -> list[dict[str, object]]:
        rows = fleet.get("workers")
        return cast("list[dict[str, object]]", rows) if isinstance(rows, list) else []

    def _workers(self, query: dict[str, list[str]]) -> Reply:
        page = _query_int(query, "page", 1, 1_000_000)
        size = _query_int(query, "page_size", DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE)
        fleet = self._read("now")
        workers = self._rows(fleet)
        search = query.get("search", [""])[-1].strip().casefold()
        if len(search) > 128:
            raise FleetError(400, "Search must be at most 128 characters.")
        # Search every worker before pagination. The overall totals and alerts
        # still reflect the entire fleet, regardless of the current filter.
        matches = [
            w for w in workers
            if not search or search in str(w.get("id", "")).casefold()
            or any(search in str(label).casefold() for label in cast("list[object]", w.get("labels", [])))
        ]
        pages = max(1, -(-len(matches) // size))
        # Clamp when a worker disappears between requests.
        page = min(page, pages)
        alerts = [
            {key: w[key] for key in ("id", "next_steps", "image") if key in w}
            for w in workers if w.get("next_steps") or w.get("image")
        ]
        return {
            "now_ms": fleet.get("now_ms"),
            "load": fleet.get("load"),
            "workers": matches[(page - 1) * size : page * size],
            "page": page,
            "pages": pages,
            "page_size": size,
            "total": len(matches),
            "fleet_total": len(workers),
            "waiting_for_approval": fleet.get("waiting_for_approval", []),
            "registers_again": fleet.get("registers_again", []),
            "stale": [
                {"id": w["id"], "last_seen_ms": w.get("last_seen_ms")}
                for w in workers if w.get("online") is False
            ],
            "alerts": alerts,
        }
