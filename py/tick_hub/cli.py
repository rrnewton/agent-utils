"""Command-line interface for tick-hub.

Subcommands:
  tick   --config FILE [--state FILE]   run one tick: emit HEALTH/ACTION/NOTE/ERROR lines
  list   --config FILE                  list the reminders + health checks
  json   --config FILE                  re-emit the config as canonical JSON
  yaml   --config FILE                  re-emit the config as YAML
  state  --state FILE                   validate + show the ops-state's own lines
  catalog     list the common health checks you can activate by name
  quickstart  print a self-contained getting-started guide
  userguide   print the full embedded user guide (the complete reference)

``list`` and ``state`` answer ``--json`` with one versioned document, and a
refused line that asked for it answers one error document. ``tick`` refuses
the flag: its line protocol streams and flushes as gates finish, so a single
document at the end would lose exactly what a killed tick had determined.

A config is a JSON or YAML file (see `quickstart` for the schema + a runnable example). `--config`
auto-detects the format by extension: `.yaml`/`.yml` load as YAML, everything else as JSON.
"""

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
import os
import re
import sys
from collections.abc import Sequence
from importlib.resources import files
from pathlib import Path

from tick_hub import __version__
from tick_hub.cadence import load_fired_state, persist_fired_state
from tick_hub.engine import run_tick
from tick_hub.io import (
    TickConfigError,
    config_from_json,
    config_from_yaml,
    config_to_json,
    config_to_yaml,
)
from tick_hub.model import EVERY_TICK, TickConfig
from tick_hub.probes import GlobFileAgeProbe, SubprocessGateRunner, wall_clock_now
from tick_hub.state import OpsState, StateError, state_lines

PROG = "tick-hub"

#: Environment variable overriding the default fired-state file location.
STATE_FILE_ENV = "TICK_HUB_STATE"

#: Default fired-state file, RELATIVE TO THE CURRENT WORKING DIRECTORY, used when neither
#: ``--fired-state`` nor ``$TICK_HUB_STATE`` is set. Created on demand.
DEFAULT_FIRED_STATE = os.path.join(".tick-hub", "state")

#: Every command this edition registers. ``plan`` and ``history`` live only in
#: the other edition, so naming one here is an invalid choice, not a guess.
_COMMANDS = ("tick", "state", "list", "json", "yaml", "catalog", "quickstart", "userguide")

#: Each command's flags that carry one value. The prescan skips a value only
#: for a flag the named command itself takes, so a path spelled ``--json``
#: or ``--help`` can't ask for a document or blame a guide, while a flag
#: that belongs elsewhere can't hide the word behind it either. The bare
#: top level and an unknown command take no value flags at all.
_VALUE_FLAGS: dict[str, frozenset[str]] = {
    "tick": frozenset(
        {"--config", "--state", "--fired-state", "--now", "--current-tick-min"}
    ),
    "state": frozenset({"--state", "--current-tick-min"}),
    "list": frozenset({"--config"}),
    "json": frozenset({"--config"}),
    "yaml": frozenset({"--config"}),
    "catalog": frozenset(),
    "quickstart": frozenset(),
    "userguide": frozenset(),
}

#: What the error document calls the flags that stand alone.
_FLAG_COMMANDS = {"--help": "help", "-h": "help", "--version": "version",
                  "--userguide": "userguide"}


def _scan_argv(argv: Sequence[str]) -> tuple[bool, str | None, str | None]:
    """Whether a broken line asked for JSON, what it names, its standalone flag.

    Only the exact ``--json`` before ``--`` counts, and the value of a flag
    the named command itself takes is skipped, so ``--json=true``,
    ``tick --config --json`` and anything behind the separator stay text.
    A value flag that belongs to another command consumes nothing here,
    exactly as it consumes nothing in the parser: argparse defers the
    unrecognized flag, so ``list --state --help`` must still show the scan
    a help standing beside something, and ``list --state --json`` a line
    that asked for JSON. The bare top level and an unknown command take no
    value flags. Abbreviations don't exist here (``allow_abbrev=False``),
    which is what keeps the scan this small. The command is the first word
    when it names one, or the flag a line opens with; anything else blames
    no command rather than guessing. A short cluster starting with ``-h``
    names help, since argparse parses the ``h`` before it refuses the
    rest, and a value attached to a standalone flag still names that flag.
    """

    words = list(argv)
    wanted = False
    scoped = words[0] if words and words[0] in _COMMANDS else None
    command: str | None = scoped
    if command is None and words:
        head = words[0].partition("=")[0]
        command = _FLAG_COMMANDS.get(head)
        if command is None and head.startswith("-h") and not head.startswith("--"):
            command = "help"
    value_flags = _VALUE_FLAGS[scoped] if scoped is not None else frozenset()
    standalone: str | None = None
    index = 0
    while index < len(words):
        word = words[index]
        if word == "--":
            break
        name, separator, _ = word.partition("=")
        if name in value_flags:
            if not separator:
                index += 1
        elif word == "--json":
            wanted = True
        elif name in _FLAG_COMMANDS or (word.startswith("-h") and not word.startswith("--")):
            if standalone is None:
                standalone = name if name in _FLAG_COMMANDS else "-h"
        index += 1
    return wanted, command, standalone


def _error_document(command: str | None, message: str, exit_code: int = 2) -> None:
    print(
        json.dumps(
            {
                "schema": "tick-hub-error/v1",
                "command": command,
                "error": message,
                "exit_code": exit_code,
            },
            indent=1,
            sort_keys=True,
        )
    )


def _refuse(argv: Sequence[str], command: str | None, message: str) -> int:
    """Print a refusal: the error document first when the line asked, words always."""

    if _scan_argv(argv)[0]:
        _error_document(command, message)
    print(f"{PROG}: {message}", file=sys.stderr)
    return 2


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    json_argv: Sequence[str] = ()

    def error(self, message: str) -> None:  # type: ignore[override]
        wanted, command, _ = _scan_argv(self.json_argv)
        if wanted:
            _error_document(command, message)
        super().error(message)


# --------------------------------------------------------------------------- colors
class Palette:
    """Minimal ANSI colorizer (stdlib only). Disabled for non-ttys and when NO_COLOR is set."""

    def __init__(self, enabled: bool) -> None:
        self.enabled = enabled

    def _wrap(self, code: str, text: str) -> str:
        return f"\033[{code}m{text}\033[0m" if self.enabled else text

    def bold(self, text: str) -> str:
        """Render ``text`` with bold emphasis when colors are enabled."""
        return self._wrap("1", text)

    def dim(self, text: str) -> str:
        """Render ``text`` with dim emphasis when colors are enabled."""
        return self._wrap("2", text)

    def green(self, text: str) -> str:
        """Render ``text`` in green when colors are enabled."""
        return self._wrap("32", text)

    def yellow(self, text: str) -> str:
        """Render ``text`` in yellow when colors are enabled."""
        return self._wrap("33", text)

    def cyan(self, text: str) -> str:
        """Render ``text`` in cyan when colors are enabled."""
        return self._wrap("36", text)


def _color_enabled(stream: object) -> bool:
    if os.environ.get("NO_COLOR"):
        return False
    isatty = getattr(stream, "isatty", None)
    return bool(callable(isatty) and isatty())


def _banner(c: Palette) -> str:
    return (
        f"{c.bold(PROG)} {c.dim('v' + __version__)}\n"
        "A single scheduled tick that funnels many recurring responsibilities, each on its own\n"
        "cadence, and emits machine-readable HEALTH/ACTION/NOTE/ERROR lines for a coordinator or\n"
        "automation to dispatch. Common host checks activate by name; reminders and gates stay caller config."
    )


def _epilog(c: Palette) -> str:
    ex = c.cyan
    return (
        f"{c.bold('examples')}\n"
        f"  {ex(f'{PROG} quickstart')}                          {c.dim('# get started (model + runnable demo)')}\n"
        f"  {ex(f'{PROG} tick --config ops.yaml')}              {c.dim('# one tick (dry-run: no state write)')}\n"
        f"  {ex(f'{PROG} tick --config ops.yaml --flush')}      {c.dim('# ...and persist the fired-state')}\n"
        f"  {ex(f'{PROG} list --config ops.yaml')}              {c.dim('# reminders + health checks')}\n"
        f"  {ex(f'{PROG} state --state host.yaml')}             {c.dim('# validate + show the ops-state lines')}\n\n"
        f"{c.dim('The fired-state (cadence epochs + reserved retry diagnostics) lives at ./.tick-hub/state by')}\n"
        f"{c.dim(f'default (override with --fired-state or ${STATE_FILE_ENV}); it is written only on --flush.')}\n"
        f"{c.dim('Nothing is discovered: --config always names the reminder set, because each manager')}\n"
        f"{c.dim('owns its own and tick runs the shell gates that file declares. list and state answer')}\n"
        f"{c.dim('--json; tick streams lines instead. Exit 0 ran or printed, 2 bad line or input.')}"
    )


CATALOG = 'Common health checks. Activate one line by name under `checks:`; the\nloader expands it into an ordinary reminder, so cadence, deadlines, and\nfired-state stay in tick-hub. A check that couldn\'t check exits 75 and\nreads as NO_RESULT, never healthy. The wrappers ship inside tick-hub\nitself. Only disk-nested-images needs a path, because its checker lives\nwith the strict-disk-usage skill.\n\n  btrfs-metadata     hourly   mount (required) warn_pct=75\n  eden-checkouts     hourly   max=5, counted from the mount table\n  bridge-health      5m       registry, bridge_state, agentctl=agentctl\n  agent-watch        15m      registry, agentctl=agentctl\n  slot-orphans       6h       project_root, wrkslots=wrkslots\n  vibe-talk-ready    5m       url (readyz, never healthz)\n  disk-nested-images 6h       checker, teams; reporter only (#3330)\n\nCopy, then fill the paths:\n\nchecks:\n  - {use: btrfs-metadata, mount: /data}\n  - {use: eden-checkouts, max: 5}\n  - {use: bridge-health, registry: ~/work/team/.agentctl, bridge_state: ~/.local/state/bridge}\n  - {use: agent-watch, registry: ~/work/team/.agentctl}\n  - {use: slot-orphans, project_root: ~/work/team}\n  - {use: vibe-talk-ready, url: "https://host.example:8422/readyz"}\n  - use: disk-nested-images\n    checker: ~/work/tools/skills/strict-disk-usage/scripts/check.py\n    teams: {team: ~/work/team}\n\nAny entry may override name or cadence_secs. Unknown names, unknown\nparameters, and bad thresholds refuse by name. The disk check reports\ngaps without enforcing; top_coordinator names the one temporary exception.\n'


# --------------------------------------------------------------------------- quickstart
def _quickstart(c: Palette) -> str:
    h = c.bold
    k = c.cyan
    return f"""{_banner(c)}

{h('The idea')}  {c.dim('- one heartbeat, many cadenced reminders, machine-readable output')}
  A "tick" is one heartbeat (a cron job, a coordinator loop, a systemd timer). On each tick the
  hub checks every DUE reminder and prints a stable, line-oriented report. A slow reminder (say a
  6-hourly sync) only appears when its cadence has elapsed; a reminder that is not due prints
  nothing. This lets ONE loop carry every recurring responsibility instead of N separate timers.

{h('1. Install')}
  python3 -m pip install tick-hub

{h('2. Write a reminder set (YAML)')}  {c.dim('- the caller plug-in; JSON works too')}
  Save as ops.yaml:
  reminders:
    - name: git_sync                 {c.dim('# a plain timed reminder')}
      cadence_secs: 21600            {c.dim('# ~6h; 0 = every tick')}
      emit: {{kind: action, skill: git-sync, title: "fetch origin and reconcile"}}
    - name: backlog                  {c.dim('# a GATED reminder that CAPTURES a live value')}
      cadence_secs: 0
      gate: {{cmd: "echo count=42", when: always, capture: true}}
      emit:
        kind: action
        skill: backlog-triage
        fields: {{threshold: "20"}}
        title: "backlog has {{count}} ready items (threshold {{threshold}})"
    - name: benchmark                {c.dim('# only fires when a state flag is truthy')}
      requires_flags: [benchmark_enabled]
      emit: {{kind: action, skill: run-benchmark, title: "refresh benchmarks"}}
  health_checks:
    - name: db_backup
      glob: "/var/backups/db-*.sql"
      threshold_secs: 93600
      detail: "newest DB snapshot"

{h('3. Run a tick')}
  {k(f'{PROG} tick --config ops.yaml')}          {c.dim('# dry-run: prints the lines, does NOT persist state')}
  {k(f'{PROG} tick --config ops.yaml --flush')}  {c.dim('# persist per-reminder last-fired epochs')}

{h('The output contract')}  {c.dim('(parse by the leading token; lines are independent)')}
  HEALTH: <check> <ok|stale|missing> age_secs=<N|NA> threshold_secs=<N> detail="..."
  ACTION: <skill> [key=value ...] title="..."
  NOTE:   <free text>
  ERROR:  <text>
  {c.dim('A caller dispatches each ACTION to the named skill/handler; HEALTH is a freshness')}
  {c.dim('signal to investigate (not a work item); NOTE is informational; ERROR needs attention.')}

{h('Reminders')}  {c.dim('(each: WHEN to check, WHETHER to fire, WHAT to emit)')}
  cadence_secs    how often to CHECK the reminder (0 = every tick; else seconds since last fire)
  requires_flags  names of ops-state flags that must ALL be truthy, or the reminder is suppressed
  gate            optional shell check: {{cmd, when: success|failure|nonempty|always, capture}}
                  {c.dim('when=success fires on exit 0; failure on non-zero; nonempty on stdout;')}
                  {c.dim('capture=true parses stdout key=value lines into fields + {{placeholders}}')}
  emit            action ({{skill, fields, title}}) or note ({{title}})

{h('The ops-state (per-host runtime state)')}  {c.dim('- YAML; strict + typed')}
  {k(f'{PROG} tick --config ops.yaml --state host.yaml')}
  enabled: true          {c.dim('# master switch; false => summary + health only, no reminders')}
  tick_frequency_min: 30 {c.dim('# desired cadence; --current-tick-min N triggers an actualize ACTION')}
  label: my-host         {c.dim('# optional identity shown in the state summary')}
  flags:                 {c.dim('# caller-defined toggles read by requires_flags (bool/int/str)')}
    benchmark_enabled: true

{h('Cadence + state files')}
  Last-fired epochs and reserved __tick_hub_internal__.* retry diagnostics share one atomic file:
    {k('./.tick-hub/state')}   {c.dim('(created on demand; override with --fired-state or $' + STATE_FILE_ENV + ')')}
  It is written ONLY on {k('--flush')}; the default dry-run mutates nothing.

{h('Exit codes')}  0 = tick ran or a reader printed | 2 = bad line, config or state
  list and state answer --json with one versioned document; a tick streams lines instead,
  and tick-hub userguide has the full contract. Nothing is discovered: --config names the set.
"""


# --------------------------------------------------------------------------- user guide
def _load_userguide() -> str:
    """Return the full user guide, read from the guide EMBEDDED IN THIS PACKAGE.

    The guide is a generated package resource (``tick_hub/USER_GUIDE.md``, declared as
    ``package-data``). Reading it via ``importlib.resources`` makes ``--userguide`` work from an
    installed wheel without relying on a source checkout."""
    return (files("tick_hub") / "USER_GUIDE.md").read_text(encoding="utf-8")


# --------------------------------------------------------------------------- loading
def _load_config(config_arg: str) -> TickConfig:
    path = Path(config_arg)
    text = path.read_text(encoding="utf-8")
    if path.suffix.lower() in (".yaml", ".yml"):
        return config_from_yaml(text)
    return config_from_json(text)


def _resolve_fired_path(fired_arg: str | None) -> Path:
    if fired_arg:
        return Path(fired_arg)
    env = os.environ.get(STATE_FILE_ENV)
    if env:
        return Path(env)
    return Path(DEFAULT_FIRED_STATE)


# --------------------------------------------------------------------------- rendering
def _render_list(cfg: TickConfig, c: Palette) -> str:
    lines: list[str] = []
    if cfg.reminders:
        lines.append(c.bold("reminders:"))
        width = max(len(r.name) for r in cfg.reminders)
        for rem in cfg.reminders:
            cadence = "every-tick" if rem.cadence_secs == EVERY_TICK else f"{rem.cadence_secs}s"
            gate = ""
            if rem.gate is not None:
                cap = ",capture" if rem.gate.capture else ""
                gate = c.dim(f" gate[{rem.gate.when.value}{cap}]")
            flags = c.dim(f" needs={','.join(rem.requires_flags)}") if rem.requires_flags else ""
            name = c.bold(f"{rem.name:<{width}}")
            kind = c.yellow(f"[{rem.emit.kind.value}]")
            target = rem.emit.skill if rem.emit.skill else rem.emit.title
            lines.append(f"  {name}  {kind} {c.cyan(cadence)} {target}{gate}{flags}")
    else:
        lines.append(c.dim("(no reminders)"))
    if cfg.health_checks:
        lines.append(c.bold("health checks:"))
        for hc in cfg.health_checks:
            lines.append(
                f"  {c.bold(hc.name)}  {c.dim(hc.glob)} "
                f"{c.cyan(f'threshold={hc.threshold_secs}s')}"
            )
    return "\n".join(lines)


# --------------------------------------------------------------------------- parser
class _ColorHelp(argparse.RawDescriptionHelpFormatter):
    """Raw formatter so our colored description/epilog render verbatim."""


def _i64_arg(value: str) -> int:
    if re.fullmatch(r"[+-]?[0-9]+", value) is None:
        raise argparse.ArgumentTypeError(f"invalid int value: {value!r}")
    try:
        parsed = int(value)
    except ValueError as exc:
        raise argparse.ArgumentTypeError(f"invalid int value: {value!r}") from exc
    if parsed < -(2**63) or parsed > 2**63 - 1:
        raise argparse.ArgumentTypeError(f"integer is outside the signed 64-bit range: {value!r}")
    return parsed


def _nonnegative_i64_arg(value: str) -> int:
    parsed = _i64_arg(value)
    if parsed < 0:
        raise argparse.ArgumentTypeError(f"value must be non-negative: {value!r}")
    return parsed


def _positive_i64_arg(value: str) -> int:
    parsed = _i64_arg(value)
    if parsed <= 0:
        raise argparse.ArgumentTypeError(f"value must be positive: {value!r}")
    return parsed


def _path_arg(value: str) -> str:
    if not value:
        raise argparse.ArgumentTypeError("a path must not be empty")
    return value


def _add_json(parser: argparse.ArgumentParser, helptext: str) -> None:
    parser.add_argument("--json", action="store_true", help=helptext)


def build_parser(argv: Sequence[str] = ()) -> argparse.ArgumentParser:
    """Build the complete command-line argument parser."""
    c = Palette(_color_enabled(sys.stdout))
    parser = _Parser(
        prog=PROG,
        allow_abbrev=False,
        formatter_class=_ColorHelp,
        description=_banner(c),
        epilog=_epilog(c),
    )
    parser.add_argument("--version", action="version", version=f"{PROG} {__version__}\ncommit {_build_commit('TICK_HUB_SOURCE_COMMIT')}")
    parser.json_argv = argv
    # Hidden alias for the userguide command, standalone only; the command
    # is the spelling the help teaches.
    parser.add_argument("--userguide", action="store_true", help=argparse.SUPPRESS)
    sub = parser.add_subparsers(dest="command", metavar="<command>", parser_class=_Parser)

    tick_p = sub.add_parser(
        "tick", allow_abbrev=False, help="run one tick (emit HEALTH/ACTION/NOTE/ERROR lines)",
        description="run one tick (emit HEALTH/ACTION/NOTE/ERROR lines). Gates are shell commands "
        "from the config and they run here, so a tick can take minutes; each line flushes as it is "
        "produced. Exit 0 means the tick ran, ERROR lines included; 2 is a bad line, config or "
        "state, or a fired-state that would not persist.",
    )
    tick_p.add_argument(
        "--config",
        type=_path_arg,
        required=True,
        metavar="FILE",
        help="reminder-set config file; .yaml/.yml load as YAML, else JSON",
    )
    tick_p.add_argument(
        "--state",
        type=_path_arg,
        metavar="FILE",
        default=None,
        help="per-host ops-state YAML (optional; a sensible enabled default is used when omitted)",
    )
    tick_p.add_argument(
        "--fired-state",
        type=_path_arg,
        metavar="FILE",
        default=None,
        help=f"cadence and reserved retry-diagnostic state file (default: ./{DEFAULT_FIRED_STATE} or "
        f"${STATE_FILE_ENV})",
    )
    tick_p.add_argument(
        "--now",
        type=_nonnegative_i64_arg,
        default=None,
        metavar="EPOCH",
        help="override the clock with an explicit epoch (seconds) for deterministic runs",
    )
    tick_p.add_argument(
        "--current-tick-min",
        type=_positive_i64_arg,
        default=None,
        metavar="N",
        help="the actually-running tick cadence in minutes; when it differs from the ops-state's "
        "tick_frequency_min, emit an actualize-tick-frequency ACTION",
    )
    tick_p.add_argument(
        "--flush",
        action="store_true",
        help="persist the advanced fired-state (default: dry-run, mutate nothing)",
    )
    tick_p.add_argument(
        "--dry-run",
        action="store_true",
        help=(
            "show EVERY reminder regardless of when it last fired, and print a line "
            "for the clean ones too (implies no state write; refuses --flush)"
        ),
    )
    tick_p.add_argument(
        "--report-pending",
        action="store_true",
        help=(
            "print a verdict for each due reminder, including CLEAN and SUPPRESSED; "
            "unlike --dry-run, preserves cadence selection and is compatible with --flush"
        ),
    )
    tick_p.add_argument(
        "--no-header",
        action="store_true",
        help="suppress the explanatory stderr banner (pure machine parsing)",
    )
    _add_json(tick_p, "refused: tick streams its line protocol (see the guide)")

    state_p = sub.add_parser(
        "state", allow_abbrev=False, help="validate + show the ops-state's own lines",
        description="validate + show the ops-state's own lines",
    )
    state_p.add_argument("--state", type=_path_arg, required=True, metavar="FILE", help="ops-state YAML file")
    state_p.add_argument(
        "--current-tick-min",
        type=_positive_i64_arg,
        default=None,
        metavar="N",
        help="the running tick cadence in minutes (drives the actualize-tick-frequency ACTION)",
    )
    _add_json(state_p, "print one tick-hub-state/v1 document instead of the lines")

    for cmd, helptext in (
        ("list", "list the reminders + health checks"),
        ("json", "re-emit the config as canonical JSON"),
        ("yaml", "re-emit the config as YAML"),
    ):
        sp = sub.add_parser(cmd, allow_abbrev=False, help=helptext, description=helptext)
        sp.add_argument(
            "--config",
            type=_path_arg,
            required=True,
            metavar="FILE",
            help="config file; .yaml/.yml load as YAML, else JSON",
        )
        _add_json(
            sp,
            "print one tick-hub-list/v1 document instead of text"
            if cmd == "list"
            else "refused: this command already prints one encoding (see the guide)",
        )

    for cmd, helptext in (
        ("catalog", "list the common health checks you can activate by name"),
        ("quickstart", "print a self-contained getting-started guide"),
        ("userguide", "print the full embedded user guide (the complete reference)"),
    ):
        sp = sub.add_parser(cmd, allow_abbrev=False, help=helptext, description=helptext)
        _add_json(sp, "refused: this is text to read or copy, not a report")
    for choice in sub.choices.values():
        if isinstance(choice, _Parser):
            choice.json_argv = argv
    return parser


# --------------------------------------------------------------------------- commands
def _cmd_tick(ns: argparse.Namespace, c: Palette) -> int:
    config_arg = ns.config if isinstance(ns.config, str) else None
    if config_arg is None:
        print(f"{PROG}: tick: --config FILE is required", file=sys.stderr)
        return 2
    try:
        cfg = _load_config(config_arg)
    except (OSError, TickConfigError) as exc:
        print(f"{PROG}: {exc}", file=sys.stderr)
        return 2

    state_arg = ns.state if isinstance(ns.state, str) else None
    state_note: str | None = None
    if state_arg is None:
        state = OpsState.default()
        state_note = "no --state file given; using the default enabled ops-state"
    elif not Path(state_arg).is_file():
        state = OpsState.default()
        state_note = f"ops-state file {state_arg} not found; using the default enabled ops-state"
    else:
        try:
            state = OpsState.load(state_arg)
        except (OSError, StateError) as exc:
            print(f"{PROG}: invalid ops-state {state_arg}: {exc}", file=sys.stderr)
            return 2

    now = int(ns.now) if isinstance(ns.now, int) else wall_clock_now()
    current_tick_min = ns.current_tick_min if isinstance(ns.current_tick_min, int) else None
    fired_path = _resolve_fired_path(ns.fired_state if isinstance(ns.fired_state, str) else None)
    dry_run = bool(ns.dry_run)
    report_pending = dry_run or bool(ns.report_pending)
    if dry_run and bool(ns.flush):
        # Refuse rather than silently ignore one of them. --dry-run reports what
        # WOULD run; --flush records what DID. Advancing the cadence from a report
        # that deliberately ignored the cadence would mark every reminder as just
        # fired, which is the one outcome that silently destroys the schedule.
        print(
            f"{PROG}: --dry-run and --flush are mutually exclusive: --dry-run ignores "
            "the fired-state, so persisting its result would reset every cadence",
            file=sys.stderr,
        )
        return 2

    # ⚠️ THE FIRED-STATE IS STILL READ AND STILL NOT WRITTEN. Passing {} to run_tick
    # is what makes this a real report of everything pending: is_due() treats a
    # reminder with no recorded epoch as never-run and therefore due, so an empty
    # mapping means "ask every reminder". The file on disk is untouched either way
    # -- run_tick is pure with respect to it and only --flush persists, which the
    # guard above has already excluded.
    fired = load_fired_state(fired_path)

    # ⚠️ THE HEADER GOES OUT BEFORE THE TICK RUNS, because the report now does too.
    # A tick can take minutes, and callers run it under an external time bound
    # that kills it. Everything this command has already determined must be on
    # stdout by then, so each line is written and FLUSHED as it is produced
    # rather than collected and printed after run_tick returns -- which, in the
    # case that matters, it never does.
    if not bool(ns.no_header):
        print(_banner(c), file=sys.stderr)
        if state_note is not None:
            print(f"{PROG}: {state_note}", file=sys.stderr)

    def emit_line(line: str) -> None:
        print(line)
        sys.stdout.flush()

    result = run_tick(
        cfg,
        state,
        now=now,
        fired={} if dry_run else fired,
        gate_runner=SubprocessGateRunner(),
        age_probe=GlobFileAgeProbe(),
        current_tick_min=current_tick_min,
        report_pending=report_pending,
        emit=emit_line,
    )

    if bool(ns.flush):
        try:
            persist_fired_state(fired_path, dict(result.fired))
        except (OSError, ValueError) as exc:
            print(f"{PROG}: cannot persist fired-state to {fired_path}: {exc}", file=sys.stderr)
            return 2
        print(f"{PROG}: fired-state persisted to {fired_path}", file=sys.stderr)
    else:
        print(
            f"{PROG}: no state write (fired-state NOT persisted; pass --flush to persist). "
            f"This still consults the fired-state, so it shows only what is DUE -- "
            f"pass --dry-run to ignore it and see everything outstanding.",
            file=sys.stderr,
        )
    return 0


def _cmd_state(ns: argparse.Namespace, argv: Sequence[str]) -> int:
    state_arg = ns.state if isinstance(ns.state, str) else None
    if state_arg is None:
        return _refuse(argv, "state", "state: --state FILE is required")
    try:
        state = OpsState.load(state_arg)
    except (OSError, StateError) as exc:
        return _refuse(argv, "state", f"invalid ops-state {state_arg}: {exc}")
    current_tick_min = ns.current_tick_min if isinstance(ns.current_tick_min, int) else None
    lines = state_lines(state, current_tick_min)
    if bool(ns.json):
        print(
            json.dumps(
                {
                    "schema": "tick-hub-state/v1",
                    "state_path": state_arg,
                    "state": state.to_obj(),
                    "current_tick_min": current_tick_min,
                    # The protocol lines ride along exactly as text prints
                    # them, so an actualize ACTION can't be re-derived
                    # differently by whoever reads the document.
                    "lines": lines,
                },
                indent=1,
            )
        )
        return 0
    for line in lines:
        print(line)
    return 0


def _cmd_config_render(
    ns: argparse.Namespace, command: str, c: Palette, argv: Sequence[str]
) -> int:
    config_arg = ns.config if isinstance(ns.config, str) else None
    if config_arg is None:
        return _refuse(argv, command, f"{command}: --config FILE is required")
    try:
        cfg = _load_config(config_arg)
    except (OSError, TickConfigError) as exc:
        return _refuse(argv, command, str(exc))
    if command == "list":
        if bool(ns.json):
            # The config comes from the canonical serializer the json
            # command prints, parsed back rather than re-described, so
            # the document can't drift from the model.
            print(
                json.dumps(
                    {
                        "schema": "tick-hub-list/v1",
                        "config_path": config_arg,
                        "config": json.loads(config_to_json(cfg)),
                    },
                    indent=1,
                )
            )
        else:
            print(_render_list(cfg, c))
    elif command == "json":
        print(config_to_json(cfg))
    elif command == "yaml":
        # config_to_yaml needs the declared PyYAML dependency; surface its absence as a clean
        # actionable message (exit 2) rather than letting TickConfigError escape as a traceback.
        try:
            text = config_to_yaml(cfg)
        except TickConfigError as exc:
            return _refuse(argv, command, str(exc))
        sys.stdout.write(text)
    return 0


#: Why --json isn't a report for these commands. A refused line still
#: answers the error document; these refusals happen before any gate runs
#: or any state is read for a tick.
_JSON_REFUSALS = {
    "tick": "--json is not valid for tick: a tick streams its line protocol and flushes "
    "each line as gates finish, so one document at the end would lose what a killed "
    "tick had already determined; parse the lines, or ask list or state for JSON",
    "json": "--json is not valid for json: the command already prints the canonical "
    "config, and list --json wraps that same config in a versioned document",
    "yaml": "--json is not valid for yaml: the command prints YAML; "
    "list --json wraps the canonical config in a versioned document",
    "catalog": "--json is not valid for catalog: the catalog is copy-paste config text",
    "quickstart": "--json is not valid for quickstart: a guide is text",
    "userguide": "--json is not valid for userguide: a guide is text",
}

def main(argv: Sequence[str] | None = None) -> int:
    """Run the command-line application and return its process status."""
    words = list(argv) if argv is not None else sys.argv[1:]
    parser = build_parser(words)
    # Help, version and the --userguide alias stand alone. Argparse prints
    # them the moment it meets them, so `--version tick` and
    # `tick --help --bogus` used to succeed on half a line, and
    # `--userguide tick --config ops.yaml` printed the guide over the tick
    # behind it. The standalone forms pass through untouched.
    _, scanned, standalone = _scan_argv(words)
    alone = words in (["-h"], ["--help"], ["--version"], ["--userguide"]) or (
        len(words) == 2 and words[0] in _COMMANDS and words[1] in ("-h", "--help")
    )
    if standalone is not None and not alone:
        return _refuse(
            words,
            scanned,
            f"{standalone} stands alone: nothing may stand beside it, "
            "because half a command line shouldn't succeed",
        )
    ns = parser.parse_args(words)
    c = Palette(_color_enabled(sys.stdout))

    if bool(ns.userguide):
        sys.stdout.write(_load_userguide())
        return 0

    command = ns.command if isinstance(ns.command, str) else None
    if command is None:
        parser.print_help()
        return 0
    if bool(getattr(ns, "json", False)) and command in _JSON_REFUSALS:
        return _refuse(words, command, _JSON_REFUSALS[command])
    if command == "catalog":
        sys.stdout.write(CATALOG)
        return 0
    if command == "quickstart":
        print(_quickstart(c))
        return 0
    if command == "userguide":
        sys.stdout.write(_load_userguide())
        return 0
    if command == "tick":
        return _cmd_tick(ns, c)
    if command == "state":
        return _cmd_state(ns, words)
    if command in ("list", "json", "yaml"):
        return _cmd_config_render(ns, command, c, words)
    parser.print_help()
    return 2

if __name__ == "__main__":
    raise SystemExit(main())


__all__ = ["main", "build_parser", "PROG", "STATE_FILE_ENV", "DEFAULT_FIRED_STATE"]
