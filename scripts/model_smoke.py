#!/usr/bin/env python3
"""Smoke-probe catalogued Muse models with one tiny sum (#3100).

Catalogue presence is not servability. This spends one tiny turn per
model, so it is an operator command, never a watcher pass.
"""
from __future__ import annotations
import argparse, json, os, subprocess, sys, time
from pathlib import Path

PROMPT = "Reply with only the sum: 17 + 25"

def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=os.environ.get("AGENTCTL_MUSE_BIN", "muse"))
    parser.add_argument("--timeout", type=float, default=120)
    parser.add_argument("models", nargs="*", help="default: the live catalogue")
    args = parser.parse_args()
    models = args.models
    if not models:
        done = subprocess.run([args.binary, "exec", "--list-models"],
                              capture_output=True, text=True, timeout=30)
        if done.returncode:
            print("cannot list models", file=sys.stderr); return 2
        models = [l.strip() for l in done.stdout.splitlines() if l.strip()]
    rows = []
    for model in models:
        started = time.monotonic()
        try:
            done = subprocess.run(
                [args.binary, "exec", "--model", model, "--reasoning-effort", "low",
                 "--no-session-log", PROMPT],
                capture_output=True, text=True, timeout=args.timeout)
            out, code = done.stdout.strip(), done.returncode
        except (OSError, subprocess.TimeoutExpired) as exc:
            out, code = str(exc), -1
        rows.append({"model": model, "ok": code == 0 and "42" in out.split(),
                     "seconds": round(time.monotonic() - started, 2),
                     "words_in": len(PROMPT.split()), "words_out": len(out.split()),
                     "exit": code, "detail": out[:200]})
    print(json.dumps(rows, indent=1))
    return 0 if any(r["ok"] for r in rows) else 1

if __name__ == "__main__":
    raise SystemExit(main())
