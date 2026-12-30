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
CATEGORY_RE = re.compile(r"[a-zA-Z0-9._-]{1,64}")
WINDOWS = ("24h", "7d")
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
        if route == "workers":
            return self._workers(query)
        if route not in ("load", "jobs"):
            return None
        window = query.get("window", ["24h"])[-1]
        if window not in WINDOWS:
            raise FleetError(400, "window must be 24h or 7d.")
        args = [route, "--window", window]
        category = query.get("category", [""])[-1]
        if route == "jobs" and category:
            if not CATEGORY_RE.fullmatch(category):
                raise FleetError(400, "category must be 1 to 64 of a-z A-Z 0-9 . _ -")
            args += ["--category", category]
        return self._read(*args)

    def _workers(self, query: dict[str, list[str]]) -> Reply:
        page = _query_int(query, "page", 1, 1_000_000)
        size = _query_int(query, "page_size", DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE)
        fleet = self._read("now")
        rows = fleet.get("workers")
        workers = cast("list[object]", rows) if isinstance(rows, list) else []
        pages = max(1, -(-len(workers) // size))
        # A page past the end shows the last one: the list can shrink between
        # two clicks.
        page = min(page, pages)
        reply: Reply = {
            "now_ms": fleet.get("now_ms"),
            "load": fleet.get("load"),
            "workers": workers[(page - 1) * size : page * size],
            "page": page,
            "pages": pages,
            "page_size": size,
            "total": len(workers),
        }
        if "waiting_for_approval" in fleet:
            reply["waiting_for_approval"] = fleet["waiting_for_approval"]
        if "registers_again" in fleet:
            reply["registers_again"] = fleet["registers_again"]
        return reply
