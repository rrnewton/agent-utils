#!/usr/bin/env python3
"""Translate gate spool entries into typed validate requests, report only (#3148).

This is the only reader of argv in the #3146 design, and it doesn't submit
anything. It turns an entry into enumerated fields or refuses it by name,
then counts the reasons, because the first question isn't whether a shadow
agrees. It's whether lanes run shapes a typed request can carry at all.

Refusals are the product here. A command the translator can't model exactly
becomes a counted exclusion rather than an approximation, free text becomes
a class beside a hash, and credited kinds aren't representable: the schema
knows shadow gates and shadow reruns, so nobody can upgrade
a shadow by editing a label.

    python3 scripts/validate_request.py report ~/.local/state/agent-utils/gate-spool
    python3 scripts/validate_request.py report DIR --json

One bad entry is a counted refusal, never a crash or a silent drop
(#3443 validate-request-cli): the sampler inherits ``translate()``, so a
poison entry that raised would block its ingest instead of counting an
exclusion, and a FIFO in the spool would hang the report. ``--json``
prints one strict ``validate-request-report/v1`` document and answers a
refusal with ``validate-request-error/v1`` carrying the same words
stderr got; an empty spool isn't the current directory, and an
unreadable one refuses rather than reporting an empty night.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import stat
import sys
from collections import Counter
from collections.abc import Mapping
from pathlib import Path
from typing import NoReturn, TextIO

SCHEMA = "agent-utils-validate-request/v1"
SPOOL_SCHEMA = "agent-utils-gate-spool/v1"
INELIGIBLE_STEPS = frozenset({"cross.dagrun.live-scope"})
RERUN_MAX_STEPS = 4
PLAN_MAX_BYTES = 1024 * 1024  # the spool cap, one range
# Judged with fullmatch, never $: Python's $ also matches before a final
# newline, so an ineligible tag, an identity hash and a refusal token
# each had a spelling with a newline attached that isn't the grammar.
_TAG = re.compile(r"[a-z0-9][a-z0-9-]*(\.[a-z0-9][a-z0-9-]*)+")
_SHA = re.compile(r"[0-9a-f]{40}")
_BOOL_OPTIONS = {
    "--keep-going": "keep_going",
    "--cross-all": "cross_all",
    "--cross-differentials": "cross_differentials",
    "--include-disabled": "include_disabled",
}
_REFUSED_OPTIONS = ("--all", "--list", "--self-test", "--allow-slot-root", "--groups")
_UNSUPPORTED_ENV = ("VALIDATE_DAGRUN_FLAGS", "GATE_PREFLIGHT_COMMAND", "GATE_KNOWN_RED")


class Refusal(ValueError):
    """One entry the typed request can't carry, with its stable reason."""

    def __init__(self, reason: str) -> None:
        self.reason = reason
        super().__init__(reason)


def _dict(value: object) -> dict[str, object]:
    return dict(value) if isinstance(value, Mapping) else {}


_TOKEN = re.compile(r"-{0,2}[A-Za-z0-9][A-Za-z0-9._:-]{0,79}|-{1,2}")


def _named(value: object) -> str:
    """An entry's word for a refusal reason, as one bounded token.

    Reasons become report lines and counter keys, so a corrupt entry
    doesn't get to forge a line or choose how long its refusal is."""
    return value if isinstance(value, str) and _TOKEN.fullmatch(value) else "unprintable"


def _string_list(value: object, field: str) -> list[str]:
    """A present field that's a list of strings, and nothing else.

    Dropping the members that aren't strings hid exactly the shapes
    that should refuse: a gate-exclusive phase of [123] read as an
    empty one, and a present-environment string hid its own name. A
    null isn't an absent field either, so absence is the caller's to
    say through ``_optional_string_list`` rather than None's to mean
    both."""
    if not isinstance(value, list) or not all(isinstance(x, str) for x in value):
        raise Refusal(f"malformed-entry:{field}")
    return list(value)


def _optional_string_list(source: Mapping[str, object], key: str,
                          field: str) -> list[str]:
    """A list of strings the writer may not have written at all."""
    return [] if key not in source else _string_list(source[key], field)


def _optional_mapping(source: Mapping[str, object], key: str,
                      field: str) -> dict[str, object]:
    """An object the writer may not have written at all. A present
    null, string or list is malformed rather than an empty object,
    because the fields inside it judge refusals."""
    if key not in source:
        return {}
    value = source[key]
    if not isinstance(value, Mapping):
        raise Refusal(f"malformed-entry:{field}")
    return dict(value)


def _free_text(value: object, kind: str) -> dict[str, object] | None:
    if not isinstance(value, str) or not value:
        return None
    return {"class": kind,
            "sha256": hashlib.sha256(value.encode("utf-8", "surrogatepass")).hexdigest()}


def _identity(entry: Mapping[str, object]) -> dict[str, object]:
    identity = _dict(entry.get("identity"))
    facts = _dict(entry.get("spool_facts"))
    # The spool identity is the single source (#3182). Old entries aren't
    # repaired from pre-queue facts, and every other half only checks it.
    if not identity.get("base_ref_sha"):
        raise Refusal("identity-unbound")
    # The writer leaves a receipt null when it couldn't build one, so
    # null is allowed here by name; anything else present is an object.
    if entry.get("receipt") is not None and not isinstance(
            entry.get("receipt"), Mapping):
        raise Refusal("malformed-entry:receipt")
    receipt = _optional_mapping(_dict(entry.get("receipt")), "identity",
                                "receipt.identity")
    ledger = _dict(entry.get("ledger_row"))
    for label, other in (("receipt", receipt), ("ledger", ledger)):
        for field in ("head_sha", "tree_at_start", "base_ref_sha", "merge_base_sha"):
            if other.get(field) and other[field] != identity.get(field):
                raise Refusal(f"identity-disagreement:{label}.{field}")
    for field, fact in (("base_ref_sha", "effective_base_ref_sha"),
                        ("merge_base_sha", "effective_merge_base_sha")):
        if facts.get(fact) and facts[fact] != identity.get(field):
            raise Refusal(f"identity-disagreement:{field}")
    result = {
        "head_sha": identity.get("head_sha"),
        "tree_sha": identity.get("tree_at_start"),
        "base_ref_sha": identity.get("base_ref_sha"),
        "merge_base_sha": identity.get("merge_base_sha"),
    }
    for field in ("head_sha", "tree_sha", "base_ref_sha"):
        if not isinstance(result[field], str) or not _SHA.fullmatch(str(result[field])):
            raise Refusal(f"missing-identity:{field}")
    if result["merge_base_sha"] is not None and (
            not isinstance(result["merge_base_sha"], str)
            or not _SHA.fullmatch(str(result["merge_base_sha"]))):
        raise Refusal("missing-identity:merge_base_sha")
    if entry.get("head_tree_sha") != result["tree_sha"]:
        # A faithful dirty snapshot would have to carry the patch, the
        # untracked files, and the index state tests might inspect.
        raise Refusal("dirty-tree")
    return result

def _common(entry: Mapping[str, object]) -> dict[str, object]:
    row = _dict(entry.get("ledger_row"))
    options = _dict(entry.get("gate_options"))
    environment = _optional_mapping(entry, "environment", "environment")
    if not isinstance(entry.get("run_id"), str) or not entry.get("run_id"):
        raise Refusal("missing-run-id")
    present = _optional_string_list(environment, "present",
                                    "environment.present")
    for name in _UNSUPPORTED_ENV:
        if name in present:
            raise Refusal(f"unsupported-environment:{name}")
    modelled = _optional_mapping(environment, "modelled",
                                 "environment.modelled")
    validate_env = _optional_mapping(environment, "validate_env",
                                     "environment.validate_env")
    invalid = _optional_string_list(environment, "invalid",
                                    "environment.invalid")
    preflight = row.get("local_preflight")
    if invalid:
        raise Refusal(f"invalid-environment:{_named(invalid[0])}")
    return {
        "schema": SCHEMA,
        "run_id": entry.get("run_id"),
        "identity": _identity(entry),
        "admission": {
            "class": options.get("class"),
            "priority": options.get("priority") or "normal",
            "priority_reason": _free_text(options.get("priority_reason"), "owner"),
            "wait_timeout": options.get("wait_timeout"),
            "memory_class": options.get("memory_class"),
            "memory_need_gib": options.get("memory_need_gib"),
            "granted_cpus": entry.get("granted_cpus"),
        },
        "pinned": {
            "gate_date": entry.get("gate_date"),
            "known_red_list_blob": row.get("known_red_list_blob"),
            # Never stringified to judge it: an integer past the
            # conversion limit reaches translate() through the sampler
            # even though the report's decoder wouldn't produce one.
            "local_preflight": ("skipped" if isinstance(preflight, str)
                                and preflight.startswith("skipped:")
                                else preflight),
            "local_preflight_skip": _free_text(
                options.get("no_local_preflight"), "lane-reason"),
            "content_preflight": row.get("preflight"),
            "environment": modelled,
            "validate_env": validate_env,
        },
        "pin_set_sha256": None,
    }


# gate.py's own launch scan (_validate_script_index), narrowed to what
# every supported CPython accepts and without its script identity
# check: the spool fact already proved which script this was, and all
# the translator still needs is where validate's arguments start. -P
# and -L aren't cluster letters on every version, and an entry often
# can't prove its interpreter, so the ambiguous letters refuse rather
# than sample a line CPython itself rejected.
_PYTHON_CLUSTER = re.compile(r"-[bBdEiIOqsSRtuvx]*([WX].*)?")
# A negative number isn't an option to argparse at all. This is the
# pattern every supported parser accepts, $ included, which is why a
# trailing newline still makes a value here and nowhere else: 3.14
# reads a negative number by its prefix and would take -1x too, but
# 3.10 and 3.12 refuse it, and a shape the translator can't model
# exactly is an exclusion rather than an approximation.
_NEGATIVE_NUMBER = re.compile(r"-\d+$|-\d*\.\d+$")


def _validate_args(command: list[str]) -> list[str]:
    """Validate's own arguments, after the interpreter and the script.

    The interpreter's options aren't validate's, so ``python3 -u`` and
    ``python3 -W ignore`` are the real runs gate.py recognised rather
    than a pair of short options to refuse. -W and -X take an argument
    and can end a cluster, ``--check-hash-based-pycs`` takes one too,
    and -c or -m stop the scan because what follows isn't a script.
    The hash option keeps its three values. -X values aren't modelled
    exactly, since unknown names are ignored while a few known ones
    are fatal, and that boundary is the issue's to state rather than
    this scan's to hide."""
    index = 1 if command and Path(command[0]).name.startswith("python") else 0
    if index:
        while index < len(command):
            word = command[index]
            if word == "--":
                index += 1
                break
            if word == "--check-hash-based-pycs":
                if index + 1 >= len(command) or command[index + 1] not in (
                        "default", "always", "never"):
                    raise Refusal("unsupported-command")
                index += 2
                continue
            cluster = _PYTHON_CLUSTER.fullmatch(word)
            if not cluster or word == "-":
                break
            index += 2 if cluster.group(1) in ("W", "X") else 1
    if index >= len(command) or not command[index] \
            or command[index].startswith("-"):
        raise Refusal("unsupported-command")
    return command[index + 1:]


def _option_like(word: str) -> bool:
    """Whether argparse would read the word as an option. A bare - and
    a negative number are positionals to it, and it takes both as a
    separate value too."""
    return len(word) > 1 and word.startswith("-") \
        and not _NEGATIVE_NUMBER.match(word)


def _split_verb(args: list[str]) -> tuple[str | None, list[str]]:
    """Validate's own verb split, because the verbs aren't positionals.

    ``all`` becomes ``--all`` and earns that name's refusal, ``adv``
    changes nothing about what parses after it, and ``commit`` or
    ``range`` demands a value that may not start with a dash. The
    value itself stays unmodelled, and an empty one leaves _main with
    no change at all, so it isn't a verb here either."""
    if not args or args[0] not in ("commit", "range", "all", "adv"):
        return None, args
    verb, rest = args[0], args[1:]
    if verb == "adv":
        return None, rest
    if verb == "all":
        return None, ["--all", *rest]
    if not rest or rest[0].startswith("-"):
        raise Refusal(f"missing-verb-value:{verb}")
    return (verb if rest[0] else None), rest[1:]


def _judge_plan(plan: Mapping[str, object]) -> None:
    """A carried plan the shadow could actually have been given."""
    try:
        sized = json.dumps(plan, sort_keys=True, allow_nan=False).encode()
    except (TypeError, ValueError, RecursionError):
        raise Refusal("request-not-json") from None
    if len(sized) > PLAN_MAX_BYTES:
        raise Refusal("plan-oversized")
    phases = plan.get("phases")
    # Exactly the two keys, as the nightly partition already judges
    # them: an extra phase dropped in silence could carry the
    # ineligible step whole. Steps get that checker's grammar too,
    # without a tighter one invented here, and they don't repeat,
    # because the sampler counts phase lengths toward its broad-green
    # threshold.
    if not isinstance(phases, Mapping) \
            or set(phases) != {"main", "gate_exclusive"}:
        raise Refusal("malformed-entry:plan.phases")
    main_phase = _string_list(phases["main"], "plan.phases")
    exclusive = _string_list(phases["gate_exclusive"], "plan.phases")
    planned = main_phase + exclusive
    if len(planned) != len(set(planned)) or any(
            not step or "," in step or step != step.strip()
            for step in planned):
        raise Refusal("malformed-entry:plan.phases")
    if exclusive:
        raise Refusal("gate-exclusive-phase")
    ineligible = sorted(INELIGIBLE_STEPS & set(planned))
    if ineligible:
        raise Refusal(f"ineligible-step:{ineligible[0]}")
    if plan.get("mode") != "path":
        raise Refusal(
            f"selection-not-landing-shaped:{_named(plan.get('mode'))}")


def _validate_request(entry: Mapping[str, object], command: list[str]) -> dict[str, object]:
    facts = _dict(entry.get("spool_facts"))
    duplicates = _optional_string_list(facts, "duplicate_options",
                                       "duplicate_options")
    if duplicates:
        raise Refusal(f"duplicate-option:{_named(duplicates[0])}")
    verb, args = _split_verb(_validate_args(command))
    for name in _REFUSED_OPTIONS:
        if name in args or any(word.startswith(name + "=") for word in args):
            raise Refusal(f"unsupported-option:{name}")
    known = set(_BOOL_OPTIONS) | {"--base", "--evidence-dir"}
    index = 0
    while index < len(args):
        word = args[index]
        index += 1
        if word.startswith("--"):
            name = word.split("=", 1)[0]
            if name not in known:
                raise Refusal(f"unsupported-option:{_named(name)}")
            if name in _BOOL_OPTIONS and "=" in word:
                # store_true never accepted it, and the typed option
                # below would read false for a flag the line carries.
                raise Refusal(f"unsupported-option:{name}")
            if verb and name == "--base":
                raise Refusal("verb-combination:--base")
            if name in ("--base", "--evidence-dir"):
                if "=" in word:
                    if not word.split("=", 1)[1]:
                        raise Refusal(f"malformed-option:{name}")
                elif index >= len(args) or not args[index] \
                        or _option_like(args[index]):
                    # The real parser won't take -h or --keep-going as
                    # a separate value, although --base=-h is its own
                    # spelling and a bare - is a value it takes.
                    raise Refusal(f"malformed-option:{name}")
                else:
                    index += 1  # the value isn't an option to scan
        elif _option_like(word):
            # -h prints help and -x refuses, so neither is a run that
            # could have run.
            raise Refusal(
                f"unsupported-option:{_named(word.split('=', 1)[0])}")
        else:
            # Anything positional that survived the verb split is a
            # remainder _main refuses as unexpected, a bare - and a
            # negative number included. A finished gate can't arrive
            # this way, but a preflight refusal can, because gate.py
            # spools it before validate's parser sees the line.
            raise Refusal(f"unexpected-argument:{_named(word)}")
    request = _common(entry)
    row = _dict(entry.get("ledger_row"))
    refused = entry.get("kind") == "preflight-refused"
    plan = entry.get("plan")
    if isinstance(plan, Mapping):
        _judge_plan(plan)
    elif refused and plan is not None:
        raise Refusal("malformed-entry:plan")
    elif not refused:
        raise Refusal(
            f"plan-unavailable:{_named(entry.get('plan_unavailable') or 'missing')}")
    request.update({
        "kind": "shadow-gate",
        "selection": "path",
        "options": {field: name in args for name, field in _BOOL_OPTIONS.items()},
        "plan": plan if isinstance(plan, Mapping) else None,
        "stop_after_preflight": refused,
        "preflight_failed_steps":
            _optional_string_list(row, "failed_steps", "failed_steps")
            if refused else [],
    })
    modelled = _dict(_dict(request.get("pinned")).get("environment"))
    options = _dict(request.get("options"))
    if (options.get("cross_differentials") or options.get("include_disabled")
            or modelled.get("AGENT_UTILS_INCLUDE_DISABLED") == "1"
            or modelled.get("AGENT_UTILS_CROSS_DIFFERENTIALS") == "1"):
        raise Refusal("timing-opt-in")
    return request

def _rerun_request(entry: Mapping[str, object], command: list[str]) -> dict[str, object]:
    """Gate.py's exact dagrun grammar, and nothing beside it."""
    if len(command) < 4 or Path(command[0]).name != "dagrun" or command[1] != "run":
        raise Refusal("unsupported-rerun-shape")
    rest = command[2:]
    tags: list[str] = []
    keep_going = False
    graph = False
    index = 0
    while index < len(rest):
        word = rest[index]
        if word == "--keep-going":
            keep_going = True
            index += 1
        elif word == "--dag" and index + 1 < len(rest):
            graph = Path(rest[index + 1]).name == "validation.dag.yaml"
            index += 2
        elif word.startswith("--dag="):
            graph = Path(word.split("=", 1)[1]).name == "validation.dag.yaml"
            index += 1
        elif word == "--selected" and index + 1 < len(rest):
            tags.extend(rest[index + 1].split(","))
            index += 2
        elif word.startswith("--selected="):
            tags.extend(word.split("=", 1)[1].split(","))
            index += 1
        else:
            raise Refusal(f"unsupported-rerun-option:{_named(word.split('=', 1)[0])}")
    tags = [tag for tag in tags if tag]
    if not graph:
        raise Refusal("rerun-graph-not-validation")
    if not tags or len(tags) > RERUN_MAX_STEPS:
        raise Refusal("rerun-step-count")
    if any(not _TAG.fullmatch(tag) for tag in tags):
        raise Refusal("rerun-step-tag")
    if INELIGIBLE_STEPS & set(tags):
        raise Refusal(f"ineligible-step:{sorted(INELIGIBLE_STEPS & set(tags))[0]}")
    if not isinstance(entry.get("rescues_run_id"), str) or not re.fullmatch(
            r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", str(entry.get("rescues_run_id"))):
        raise Refusal("rerun-rescues-nothing")
    request = _common(entry)
    modelled = _dict(_dict(request.get("pinned")).get("environment"))
    if modelled.get("AGENT_UTILS_INCLUDE_DISABLED") == "1" or modelled.get("AGENT_UTILS_CROSS_DIFFERENTIALS") == "1":
        raise Refusal("timing-opt-in")
    request.update({
        "kind": "shadow-rerun",
        "rescues_run_id": entry.get("rescues_run_id"),
        "selected_steps": tags,
        "keep_going": keep_going,
        "plan": None,
    })
    return request


# serde_json refuses the 128th container, so 127 is the deepest
# document its default limit reads.
_MAX_JSON_DEPTH = 127


def _is_strict_json(value: object, limit: int = _MAX_JSON_DEPTH) -> bool:
    """Whether a strict caller can read the value back: JSON's own
    types with string keys, no NaN or Infinity, no lone surrogate
    (serde refuses one), integers serde's Number holds exactly, and
    no nesting past ``limit`` containers. Past u64 serde_json reads a
    lossy f64 until 10**309, which it refuses outright, and Python's
    loader happily produces both, so strict shouldn't quietly mean
    only Python. The walk is iterative and runs first, so the encoder
    never meets a value deep enough to trouble it."""
    pending: list[tuple[object, int]] = [(value, 1)]
    while pending:
        item, depth = pending.pop()
        if isinstance(item, Mapping):
            if depth > limit:
                return False
            for key, child in item.items():
                if not isinstance(key, str) or any(
                        0xD800 <= ord(c) <= 0xDFFF for c in key):
                    return False
                pending.append((child, depth + 1))
        elif isinstance(item, list):
            if depth > limit:
                return False
            pending.extend((child, depth + 1) for child in item)
        elif isinstance(item, str):
            if any(0xD800 <= ord(c) <= 0xDFFF for c in item):
                return False
        elif isinstance(item, int):
            if not -(2 ** 63) <= item <= 2 ** 64 - 1:
                return False
        elif item is not None and not isinstance(item, float):
            return False
    try:
        json.dumps(value, allow_nan=False)
    except (TypeError, ValueError, RecursionError):
        return False
    return True

def translate(entry: Mapping[str, object]) -> dict[str, object]:
    """One spool entry as a typed request, or a named refusal.

    Any JSON-shaped entry gets one of those two answers. Fields the
    request carries through can still hold a NaN or a lone surrogate,
    so the finished request is judged whole rather than field by
    field, which keeps the next carried field covered too."""
    request = _translate(entry)
    # Two containers short of the limit: the report wraps a request
    # in its root and its list, and that wrapped document is the one
    # calling itself strict.
    if not _is_strict_json(request, _MAX_JSON_DEPTH - 2):
        raise Refusal("request-not-json")
    return request


def _translate(entry: Mapping[str, object]) -> dict[str, object]:
    if entry.get("schema") != SPOOL_SCHEMA:
        raise Refusal("unknown-spool-schema")
    raw_argv = entry.get("argv")
    # The old check compared _strings(argv) with itself, so it couldn't
    # fail and a non-string word simply vanished from the command.
    if (not isinstance(raw_argv, list) or not raw_argv
            or not all(isinstance(word, str) for word in raw_argv)):
        raise Refusal("argv-not-strings")
    command = list(raw_argv)
    # The containers that judge refusals, exact when they stand there:
    # a null ledger row isn't an empty one.
    row = _optional_mapping(entry, "ledger_row", "ledger_row")
    options = _optional_mapping(entry, "gate_options", "gate_options")
    facts = _optional_mapping(entry, "spool_facts", "spool_facts")
    if row.get("nested_phase"):
        raise Refusal("nested-gate")
    if entry.get("kind") == "preflight-refused":
        if row.get("preflight") != "failed":
            raise Refusal("missing-local-pass-marker")
    if options.get("rerun") is True:
        return _rerun_request(entry, command)
    if facts.get("recognised_validate") is True:
        return _validate_request(entry, command)
    # Recognition happened in gate.py, by resolved script identity. An
    # entry without that fact names a shape nobody proved was validate.
    raise Refusal("unsupported-command")


def _read_json(path: Path) -> object:
    """One regular file as strict JSON.

    Only a regular file opens, because a FIFO named like an entry
    would hang the report on a writer nobody promised. The check is
    on the descriptor the open returned, with O_NONBLOCK on that same
    open, since a name swapped between a path check and a blocking
    open would hang it just the same and lanes replace entries in
    that directory as a matter of course; the workstream checker
    settled this shape, and links still follow the way they did.
    NaN and its neighbours aren't JSON, whatever Python's loader
    accepts."""
    def _constant(name: str) -> object:
        raise ValueError(name)
    descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NONBLOCK)
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise ValueError(f"{path.name} isn't a regular file")
        chunks = []
        while True:
            chunk = os.read(descriptor, 1024 * 1024)
            if not chunk:
                break
            chunks.append(chunk)
    finally:
        os.close(descriptor)
    return json.loads(b"".join(chunks).decode("utf-8"),
                      parse_constant=_constant)

def report(root: Path) -> dict[str, object]:
    """Counts over a spool, with the requests it could carry.

    An unreadable directory raises OSError rather than counting an
    empty spool: glob would have answered nothing there, silently."""
    requests: list[dict[str, object]] = []
    refusals: Counter[str] = Counter()
    entries = 0
    for name in sorted(os.listdir(root)):
        if not name.endswith(".json") or name == "counters.json":
            continue
        entries += 1
        try:
            entry = _read_json(root / name)
        except (OSError, UnicodeError, ValueError, RecursionError):
            # ValueError covers the decode error, a refused constant
            # and an integer past the conversion limit; nesting past
            # the decoder is the recursion beside them.
            refusals["unreadable-entry"] += 1
            continue
        if not isinstance(entry, Mapping):
            refusals["unreadable-entry"] += 1
            continue
        try:
            requests.append(translate(entry))
        except Refusal as refusal:
            refusals[refusal.reason] += 1
    counters: object = {}
    try:
        read = _read_json(root / "counters.json")
        # One container short, for the report root around them.
        counters = read if isinstance(read, dict) \
            and _is_strict_json(read, _MAX_JSON_DEPTH - 1) else {}
    except (OSError, UnicodeError, ValueError, RecursionError):
        pass
    return {
        "entries": entries,
        "translated": len(requests),
        "refusals": dict(sorted(refusals.items())),
        "spool_counters": counters,
        "requests": requests,
    }


def _shown(text: str) -> str:
    """Text with each lone surrogate in its literal spelling, so a
    path that isn't UTF-8 reads the same in the document and on
    stderr, and a strict caller can read both."""
    return "".join(f"\\u{ord(c):04x}" if 0xD800 <= ord(c) <= 0xDFFF else c
                   for c in text)


def _write(fd: int, text: str) -> OSError | None:
    """All of ``text`` to a descriptor, or the failure that stopped it.
    Backslashreplace keeps the spelling ``_shown`` uses, where
    surrogateescape would put the raw byte back."""
    data = text.encode("utf-8", "backslashreplace")
    while data:
        try:
            written = os.write(fd, data)
        except OSError as exc:
            return exc
        if written <= 0:
            return OSError("the write made no progress")
        data = data[written:]
    return None


def _stdout(text: str, what: str) -> bool:
    failure = _write(1, text)
    if failure is None:
        return True
    _write(2, f"validate-request: cannot write {what} to stdout: {failure}\n")
    return False


def _error(command: str | None, message: str) -> bool:
    return _stdout(json.dumps(
        {"schema": "validate-request-error/v1", "command": command,
         "message": _shown(message), "exit_code": 2},
        sort_keys=True, allow_nan=False) + "\n", "the error document")


def _json_in_argv(argv: list[str]) -> bool:
    """Only the exact ``--json``, and only before ``--``, earns a
    document for a line the parser itself refuses."""
    for word in argv:
        if word == "--":
            return False
        if word == "--json":
            return True
    return False


class _Parser(argparse.ArgumentParser):
    """Argparse, except a --json caller gets the error document too."""

    words: list[str] = []
    namespace: argparse.Namespace | None = None

    def print_help(self, file: TextIO | None = None) -> None:  # type: ignore[override]
        if file is not None:
            super().print_help(file)
            return
        if not _stdout(self.format_help(), "the help"):
            raise SystemExit(2)

    def error(self, message: str) -> NoReturn:
        if _json_in_argv(self.words):
            parsed = getattr(self.namespace, "command", None)
            _error(parsed if parsed == "report" else None, message)
        _write(2, self.format_usage())
        _write(2, f"{self.prog}: error: {message}\n")
        raise SystemExit(2)


def main(argv: list[str] | None = None) -> int:
    words = list(sys.argv[1:]) if argv is None else list(argv)
    # Exact flags only, as validate itself has it: an abbreviated --jso
    # would print a document with a spool while only the exact --json
    # earns one for a line the parser refuses.
    parser = _Parser(prog="validate_request", description=__doc__,
                     allow_abbrev=False)
    parser.words = words
    namespace = argparse.Namespace()
    parser.namespace = namespace
    parser.add_argument("command", choices=["report"])
    parser.add_argument("spool", help="the gate-spool directory to count")
    parser.add_argument("--json", action="store_true",
                        help="print one validate-request-report/v1 document, "
                             "the typed requests beside the counts, and answer "
                             "a refusal with validate-request-error/v1")
    args = parser.parse_args(words, namespace)

    def refuse(message: str) -> int:
        if args.json:
            _error(args.command, message)
        _write(2, f"validate-request: {_shown(message)}\n")
        return 2
    if not args.spool:
        return refuse("the spool must not be empty")
    root = Path(args.spool)
    if not root.is_dir():
        return refuse(f"{root} is not a spool directory")
    try:
        result = report(root)
    except OSError as exc:
        return refuse(f"cannot read spool {root}: {exc.strerror or exc}")
    if args.json:
        document = {"schema": "validate-request-report/v1",
                    "command": args.command, **result}
        return 0 if _stdout(json.dumps(document, indent=2, sort_keys=True,
                                       allow_nan=False) + "\n",
                            "the report") else 2
    lines = [f"spool: {result['entries']} entries, "
             f"{result['translated']} translated"]
    for reason, count in _dict(result.get("refusals")).items():
        lines.append(f"  refused {count}: {reason}")
    if result.get("spool_counters"):
        lines.append("  counters: " + json.dumps(
            result["spool_counters"], sort_keys=True, allow_nan=False))
    return 0 if _stdout("\n".join(lines) + "\n", "the report") else 2


if __name__ == "__main__":
    raise SystemExit(main())
