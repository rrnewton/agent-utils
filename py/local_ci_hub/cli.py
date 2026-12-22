"""local-ci-hub: validation on a dev box, with local+remote evidence in one ledger."""
from __future__ import annotations

def _build_commit(env: str) -> str:
    import os as _os, re as _re, subprocess as _sp, sys as _sys
    if not any(len(a.split("=")[0])>2 and "--version".startswith(a.split("=")[0]) for a in _sys.argv[1:]): return "unknown"  # incl. argparse abbreviations (--vers)
    value = _os.environ.get(env, "")
    if _re.fullmatch(r"[0-9a-f]{40}", value): return value
    try:
        d = str(__import__("pathlib").Path(__file__).parent)
        if _sp.run(["git","-C",d,"ls-files","--error-unmatch",__import__("pathlib").Path(__file__).name],capture_output=True,timeout=2).returncode: return "unknown"
        out=_sp.run(["git","-C",d,"rev-parse","HEAD"],capture_output=True,text=True,timeout=2)
        return out.stdout.strip() if _re.fullmatch(r"[0-9a-f]{40}", out.stdout.strip()) else "unknown"
    except Exception: return "unknown"


import argparse
import json
import shutil
import sys
from pathlib import Path

from . import health as health_mod
from . import host_limits
from . import land as land_mod
from . import receipt as receipt_mod
from . import remote as remote_mod
from . import runner
from .config import ConfigError, load
from .ledger import Ledger, digest

QUICKSTART = """local-ci-hub quickstart (toy/local-only loop, under 5 minutes)
  1. Write local-ci-hub.toml (see `local-ci-hub userguide`), or rely on local-only defaults.
  2. local-ci-hub doctor
  3. local-ci-hub run start --wait        # runs your validate command, records the ledger
  4. local-ci-hub receipt show HEAD       # what is proven about this commit?
  5. local-ci-hub ledger query            # the evidence behind the verdict
Health: local-ci-hub health. Remote (if configured): local-ci-hub remote status.
Landing primitives: local-ci-hub land acquire|release|verify."""

USERGUIDE = """local-ci-hub userguide
Objects: run (executions on this machine), ledger (append-only evidence),
receipt (verdict for one exact commit), remote (GitHub read/dispatch),
health (configured probes; scheduling is external), land (lock+verify).
Config: local-ci-hub.toml in the project root. [validate] command is yours;
[ledger] location/team/publish (none|git) and counted_repos (repository
identities this ledger counts; rows with no repo always count);
[remote] provider (none|github);
[receipt] qualifying is an AND list from {local-ledger-pass, remote-pass}
and release_payload is the canonical release identity a PASS must carry.
Host limits: one admin-installed host file caps concurrency, cleanup
debt, disk floor and per-run box ceilings for every instance on the
host; project requests only clamp down under it. With no host file the
tool runs on conservative built-in limp limits and warns on every run;
doctor reports the missing file as an error and shows every effective
value with its source. Admission is live, from measured headroom: a
refusal is no result, never a test failure. Sweep deletions defer
while a measurement hold or host quiet is active.
Local-only: provider=none and publish=none needs no network or credentials.
Every subcommand accepts --json. Exit codes: 0 ok/qualified/pass,
1 not-qualified or real test failure, 2 usage/config error,
75 could-not-run or refused (no result was produced)."""


def _out(obj: object, as_json: bool) -> None:
    if as_json or not isinstance(obj, (dict, list)):
        print(json.dumps(obj, indent=1, sort_keys=True) if isinstance(obj, (dict, list)) else obj)
        return
    if isinstance(obj, dict):
        for k, v in obj.items():
            print(f"{k}: {v}")
    else:
        for row in obj if isinstance(obj, list) else []:
            print(row)


class _VersionAction(argparse.Action):
    """Print --version verbatim, then exit.

    argparse's own version action reflows the text through the help
    formatter, which under the default formatter collapses the
    canonical "<tool> <version>\ncommit <sha>" stamp onto one line
    (or wraps it mid-stamp), diverging from the Rust edition.
    """

    def __init__(self, option_strings: list[str], version: str,
                 dest: str = argparse.SUPPRESS) -> None:
        super().__init__(option_strings=option_strings, dest=dest,
                         default=argparse.SUPPRESS, nargs=0,
                         help="show program's version number and exit")
        self.version = version

    def __call__(self, parser: argparse.ArgumentParser,
                 namespace: argparse.Namespace, values: object,
                 option_string: str | None = None) -> None:
        print(self.version)
        parser.exit()


def _split_landing(words: list[str]) -> tuple[list[str], list[str]]:
    """Split a landing command off ``words``, or leave the line alone.

    Python 3.10's argparse refuses the separator itself where newer
    interpreters accept it, so ``land`` needs its trailing command cut
    before parsing. Only ``land`` in command position earns that: the
    globals are walked the way argparse walks them, abbreviations
    included, so an option value that happens to read ``land`` can't
    truncate another subcommand's line. Anything the walk can't prove
    goes to argparse whole, and argparse answers for it.
    """
    globals_ = ("config", "json", "version", "help")
    index = 0
    separator: int | None = None
    while index < len(words):
        word = words[index]
        if word == "--":
            separator = index
            index += 1
            break
        if not word.startswith("-") or word == "-":
            break
        if not word.startswith("--"):
            return words, []
        name, equals, _value = word[2:].partition("=")
        matches = [g for g in globals_ if g.startswith(name)] if name else []
        if len(matches) != 1:
            return words, []
        if matches[0] == "config":
            index += 1 if equals else 2
        elif matches[0] == "json" and not equals:
            index += 1
        else:
            return words, []
    if index >= len(words) or words[index] != "land":
        return words, []
    # A separator in command position only ended the globals, and 3.10
    # would read that one as the subcommand too.
    if separator is not None:
        words = words[:separator] + words[separator + 1:]
        index -= 1
    if "--" not in words[index + 1:]:
        return words, []
    cut = words.index("--", index + 1)
    return words[:cut], words[cut + 1:]


def main(argv: list[str] | None = None) -> int:
    """Run the local-ci-hub command line; returns the process exit code."""
    words = list(sys.argv[1:] if argv is None else argv)
    if "--userguide" in words:
        print(USERGUIDE)
        return 0
    # A landing command after -- belongs to that command, not to this
    # parser, so every supported interpreter reads the same argv.
    words, landing = _split_landing(words)
    p = argparse.ArgumentParser(prog="local-ci-hub", description="Validation on a dev box: run, ledger, receipt, remote, health, land.")
    p.add_argument("--config", type=Path)
    p.add_argument("--json", action="store_true")
    p.add_argument("--version", action=_VersionAction, dest=argparse.SUPPRESS, version=f"local-ci-hub 0.3.4\ncommit {_build_commit('LOCAL_CI_HUB_SOURCE_COMMIT')}")
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("quickstart", help="print the five-minute local-only quickstart", description="Print the toy local-only quickstart (config, doctor, run start --wait, receipt show, ledger query) and exit 0 without reading config or running anything.")
    sub.add_parser("userguide", help="print the local-ci-hub user guide", description="Print the full user guide (objects, config file, host limits, exit codes) and exit 0 without reading config or running anything.")
    sub.add_parser("doctor", help="check this host and configuration", description="Report whether git, the config, the validate command, provider tooling, and the host-limits file are usable on this host, with measured headroom, live run counts, and every effective host limit; exit 0 only when every check passes.")
    r = sub.add_parser("run", help="start, list, stop, and sweep validation runs", description="Manage validation executions on this machine (start, list, status, stop, sweep) under the configured validate command and host admission limits; choose the operation as the next argument."); rs = r.add_subparsers(dest="op", required=True)
    for op, help_text, description_text in (
        ("start", "start one validation run and wait for it",
         "Start the configured validate command for --commit/--cell under host admission "
         "(waiting up to --admission-wait-secs), wait for it to finish, record its "
         "evidence in the ledger, and exit with its verdict (75 when refused with no result)."),
        ("list", "list validation runs on this machine",
         "List the validation run handles recorded on this machine with their states; "
         "starts and stops nothing."),
        ("stop", "stop one validation run",
         "Stop the one running validation named by RUN_ID on this machine and report "
         "its final state."),
        ("status", "show validation run states",
         "Show the validation run handles recorded on this machine with their states "
         "(the same read as list); starts and stops nothing."),
        ("sweep", "sweep finished run state and cleanup debt",
         "Sweep finished run handles and cleanup debt on this machine under the host "
         "limits, deferring deletions while a measurement hold or host-quiet period is active."),
    ):
        q = rs.add_parser(op, help=help_text, description=description_text)
        q.add_argument("--wait", action="store_true"); q.add_argument("--commit", default=""); q.add_argument("--cell", default=""); q.add_argument("--admission-wait-secs", type=float, default=0.0); q.add_argument("run_id", nargs="?")
    led = sub.add_parser("ledger", help="append, publish, and query ledger evidence", description="Work with the append-only evidence ledger (append, publish, ingest, query, newest-green, first-bad, digest) that receipts are judged from; choose the operation as the next argument."); ls = led.add_subparsers(dest="op", required=True)
    for op, help_text, description_text in (
        ("append", "append one result row to the ledger",
         "Append one evidence row for --commit with --result (default PASS) and "
         "--cell to the local ledger."),
        ("publish", "publish local ledger rows",
         "Publish the local ledger rows through the configured ledger publish channel "
         "(none or git) and report how many rows the ledger then holds."),
        ("query", "query ledger rows",
         "Print ledger evidence rows, or only the rows for --commit when given, "
         "as text or JSON with --json."),
        ("newest-green", "newest passing commit for a cell",
         "Print the newest green (passing) ledger row for --cell, or result none "
         "when the ledger holds no passing row for it."),
        ("first-bad", "first failing commit for a cell",
         "Print the first bad (failing) ledger row for --cell, or result none when "
         "the ledger holds no failing row for it."),
        ("ingest", "ingest rows by publishing the ledger",
         "Ingest pending evidence by publishing the local ledger through its "
         "configured channel and report how many rows it then holds (the same "
         "publish path as ledger publish)."),
        ("digest", "print one row's evidence digest",
         "Print the evidence digest of the first ledger row for --commit, naming "
         "whether the digest is the row's external digest or the built-in canonical digest."),
    ):
        q = ls.add_parser(op, help=help_text, description=description_text)
        q.add_argument("--commit", default=""); q.add_argument("--result", default="PASS"); q.add_argument("--cell", default="")
    rec = sub.add_parser("receipt", help="show or verify the verdict for one commit", description="Show the receipt verdict for one exact commit (show/verify), or generate the frozen below-schema-6 era list bounded by a cutoff record id (era-list); exit 0 only when the commit qualifies."); rec.add_argument("op", choices=["show", "verify", "era-list"]); rec.add_argument("commit", nargs="?", default="")
    rem = sub.add_parser("remote", help="read or dispatch remote GitHub validation", description="Report remote provider status (status) or dispatch the configured GitHub workflow --workflow at --ref (dispatch); with provider none this stays local and reports disabled."); rem.add_argument("op", choices=["status", "dispatch"]); rem.add_argument("--workflow", default=""); rem.add_argument("--ref", default="")
    hea = sub.add_parser("health", help="run the configured health probes", description="Run the configured health probes (only --probe when named) and report pass or fail; scheduling of probes is external to this tool."); hea.add_argument("--probe", default="")
    lan = sub.add_parser("land", help="acquire, release, run under, and verify the landing lock", description="Landing primitives over the single-holder lock: acquire or release it as --holder, run one command while holding it (run), or verify --commit is an ancestor of --target (verify)."); lan.add_argument("op", choices=["acquire", "release", "run", "verify"]); lan.add_argument("--holder", default="agent"); lan.add_argument("--commit", default=""); lan.add_argument("--target", default="HEAD"); lan.add_argument("command", nargs="*")
    args = p.parse_args(words)
    if landing:
        # Words before the separator are the command's own prefix.
        args.command = [*args.command, *landing]
    if args.cmd == "quickstart":
        print(QUICKSTART); return 0
    if args.cmd == "userguide":
        print(USERGUIDE); return 0
    try:
        cfg = load(args.config)
    except ConfigError as exc:
        print(f"config error: {exc}", file=sys.stderr); return 2
    if args.cmd == "doctor":
        import os as _os
        import time as _time

        eff = host_limits.load_effective(reader="doctor")
        head = host_limits.sample_headroom()
        handles = eff.state_root / "runs"
        handles.mkdir(parents=True, exist_ok=True)
        v, y, pending = runner.count_live(handles, _time.time())
        free_bytes, free_components = host_limits.measure_free_bytes(cfg.root)
        gate_g, gate_cap, gate_note = host_limits.count_gate_runs()
        deferred, defer_sources = host_limits.sweep_deferral(_time.time())
        total = host_limits.mem_total_bytes()
        sanity: list[str] = []
        if total > 0 and eff.memory_max_bytes > total:
            sanity.append("run_scope.memory_max_bytes exceeds MemTotal")
        other_root = cfg.state_dir / "runs"
        other_handles = 0
        if other_root.is_dir() and other_root.resolve() != handles.resolve():
            other_handles = sum(1 for _ in other_root.glob("*.json"))
        host_section: dict[str, object] = {
            "limits": eff.as_dict(), "headroom": head.as_dict(),
            "live": {"v": v, "y": y, "p": pending, "cleanup_pending_max": eff.cleanup_pending_max},
            "free": {"bytes": free_bytes, "floor": eff.slot_fs_min_free_bytes,
                     "components": free_components},
            "gate": {"g": gate_g, "g_cap": gate_cap, "note": gate_note,
                     "reads_host_limits": False},
            "sweep_deferral": {"deferred": deferred, "sources": defer_sources},
            "other_root_handles": other_handles,
            "mem_total_bytes": total, "sanity_errors": sanity,
            "unknown_key_errors": list(eff.unknown_keys),
            "state_root_problems": host_limits.check_state_root(eff.state_root),
        }
        if other_handles:
            host_section["other_root_error"] = (
                f"run handles exist under another root {other_root}; "
                "cleanup debt there stays visible until swept or retired")
        checks = {
            "git": bool(shutil.which("git")), "config": str(cfg.path),
            "validate_command": cfg.validate_command, "provider": cfg.provider,
            "ledger": str(cfg.ledger_file), "gh_needed": cfg.provider != "none",
            "gh": bool(shutil.which("gh")) if cfg.provider != "none" else "not-required",
            "host_limits": host_section,
            "host": _os.uname().nodename.split(".")[0] if hasattr(_os, "uname") else "",
        }
        ok = bool(checks["git"]) and not eff.errors and not sanity and not other_handles
        _out({"schema": "local-ci-hub/doctor/v1", "ok": ok, "checks": checks}, args.json)
        return 0 if ok else 1
    if args.cmd == "run":
        res: object = {}
        if args.op == "start":
            res = runner.start(cfg, wait=True, commit=args.commit, cell=args.cell,
                               admission_wait_s=args.admission_wait_secs)
        elif args.op == "sweep":
            res = runner.sweep(cfg)
        elif args.op == "stop":
            res = runner.stop(cfg, args.run_id or "")
        else:
            res = runner.list_runs(cfg)
        _out(res, args.json)
        if isinstance(res, dict):
            if res.get("state") == "refused" or res.get("outcome") == "no_result":
                return 75
            if res.get("result") in ("FAIL", "TIMEOUT", "fail", "timeout"):
                return 1
            code = res.get("exit_code")
            if isinstance(code, int) and code in (0, 1, 75):
                return code
        return 0
    if args.cmd == "ledger":
        ledger = Ledger(cfg)
        if args.op == "append":
            res = ledger.append_result(commit=args.commit, result=args.result, cell=args.cell)
        elif args.op in ("publish", "ingest"):
            Ledger(cfg).publish(); res = {"rows": len(ledger.rows())}
        elif args.op == "digest":
            row = (ledger.for_commit(args.commit) or [{}])[0]
            res = {"commit": args.commit, "digest": ledger.external_digest(row) or digest(row), "source": "external" if ledger.external_digest(row) else "builtin"}
        elif args.op == "newest-green":
            res = ledger.newest_green(args.cell) or {"result": "none"}
        elif args.op == "first-bad":
            res = ledger.first_bad(args.cell) or {"result": "none"}
        else:
            rows_out = ledger.rows() if not args.commit else ledger.for_commit(args.commit)
            _out(rows_out, args.json); return 0
        _out(res, args.json); return 0
    if args.cmd == "receipt":
        if args.op == "era-list":
            import hashlib as _hl
            from .ledger import Ledger as _Led, canonical_bytes as _canon
            if cfg.era_records:
                print("era_records is already set; refusing to regenerate the frozen era list", file=sys.stderr)
                return 2
            if not args.commit:
                print("receipt era-list needs a cutoff record id: receipt era-list <run-id>", file=sys.stderr)
                return 2
            # Generation sees every row, including foreign ones the
            # receipt fold would drop: the frozen list is about
            # what exists, not what counts.
            import dataclasses as _dc
            _repos = set(cfg.counted_repos)
            _led0 = _Led(cfg)
            for _e in _led0.events():
                _candidates = [_e, _e.get("legacy_row")]
                _codec = _e.get("legacy_row_codec")
                if isinstance(_codec, dict) and _codec.get("codec") == "row-ref/v1":
                    _resolved, _ok = _led0._resolve_ref(_codec, host=None)
                    if _ok:
                        _candidates.append(_resolved)
                for _src in _candidates:
                    if isinstance(_src, dict) and isinstance(_src.get("repo"), str):
                        _repos.add(str(_src["repo"]))
            _gen_cfg = _dc.replace(cfg, counted_repos=list(_repos))
            all_rows = _Led(_gen_cfg).rows()
            cutoff = None
            for row in all_rows:
                if (row.get("record_id") or row.get("run_id")) == args.commit:
                    cutoff = row
                    break
            if cutoff is None:
                # The cutoff may name a row whose evidence does not
                # resolve; its envelope still bounds generation.
                for _e in _Led(cfg).events():
                    if (_e.get("record_id") or _e.get("run_id")) == args.commit:
                        cutoff = _e
                        break
            if cutoff is None:
                print(f"cutoff record {args.commit} not found in the ledger", file=sys.stderr)
                return 2
            import datetime as _dt
            def _stamp(row: dict[str, object]) -> _dt.datetime | None:
                raw = row.get("finished_at")
                if not isinstance(raw, str):
                    return None
                try:
                    parsed = _dt.datetime.fromisoformat(raw.replace("Z", "+00:00"))
                except ValueError:
                    return None
                return parsed if parsed.tzinfo is not None else None
            bound = _stamp(cutoff)
            if bound is None:
                print(f"cutoff record {args.commit} has no parseable, "
                      "timezone-aware finished_at; name a timed cutoff record",
                      file=sys.stderr)
                return 2
            entries: list[str] = []
            for row in all_rows:
                ver = row.get("schema_version")
                if isinstance(ver, int) and not isinstance(ver, bool) and ver >= 6:
                    continue  # only below-schema-6 rows can be era records
                # Foreign rows bound the search but are never
                # listed: only this configuration's counted rows
                # can become era records.
                _repo = row.get("repo")
                _allowed = set(cfg.counted_repos) | set(cfg.repo_aliases)
                if cfg.repo:
                    _allowed.add(cfg.repo)
                if _repo is not None and _repo not in _allowed:
                    continue
                when = _stamp(row)
                if when is None or when > bound:
                    continue  # bounded by record time, never shard path order
                body = {k: v for k, v in row.items() if not str(k).startswith("_") and k != "digest"}
                ident = row.get("record_id") or row.get("run_id")
                if not isinstance(ident, str) or not ident:
                    continue
                entries.append(f"{ident}:{_hl.sha256(_canon(body)).hexdigest()}")
            if args.json:
                _out({"schema": "local-ci-hub/era-list/v1", "era_records": entries}, True)
            else:
                print("era_records = [" + ", ".join(f'"{e}"' for e in entries) + "]")
            return 0
        res = receipt_mod.show(cfg, args.commit)
        _out(res, args.json)
        return 0 if res["qualified"] else 1
    if args.cmd == "remote":
        res = remote_mod.dispatch(cfg, args.workflow, args.ref) if args.op == "dispatch" else remote_mod.status(cfg)
        _out(res, args.json); return 0 if res.get("status") in ("ok", "disabled") else 1
    if args.cmd == "health":
        res = health_mod.run_probes(cfg, args.probe)
        _out(res, args.json); return 0 if res["status"] == "pass" else 1
    if args.cmd == "land":
        if args.op == "acquire":
            res = land_mod.acquire(cfg, args.holder)
        elif args.op == "release":
            res = land_mod.release(cfg, args.holder)
        elif args.op == "run":
            cmd = args.command[1:] if args.command[:1] == ["--"] else args.command
            res = land_mod.run_locked(cfg, args.holder, cmd) if cmd else {"status": "usage-error", "reason": "land run needs a command after --"}
            _out(res, args.json); code = res.get("exit_code", 1); return code if isinstance(code, int) else 1
        else:
            res = land_mod.verify(cfg, args.commit, args.target)
        _out(res, args.json); return 0 if res.get("status") in ("acquired", "released", "free") or res.get("ancestor") else 1
    return 2
