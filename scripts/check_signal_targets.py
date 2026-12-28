#!/usr/bin/env python3
"""Refuse a signal sent to a process the sender did not record (#2759).

On 2026-12-03 a test grandchild signalled its parent meaning to reach the
gate that started it; the orphan's parent was the user service manager, and
the signal stopped every user service. Runners now hold orphan custody
(`scripts/orphan_custody.py`), and this check refuses the pattern at its
source so a future test cannot rely on custody alone:

* a signal to the sender's parent or reaper (`getppid()`, `$PPID`,
  `process.ppid`, `parent_id()`);
* a signal through the `kill` program to a negative, computed target without
  `--` before it: procps reads `-12345` as `-1`, every process (#698);
* a signal to pid 1, or to every process (`-1`, and `0` for the caller's
  process group);
* in tests and repository scripts, a signal to a pid read from a file or
  the environment (including argv), which names a process the sender never
  started and cannot authenticate.

A send is accepted when its target was compared with a recorded value
before sending -- the guarded form `if os.getppid() == recorded:` and its
identity-checked marker-file cousins -- or when
`validation/signal-targets.toml` allowlists its file and pattern with a
reason (the pid-namespace cases, where pid 1 and `-1` are confined to a
namespace the sender owns). An allowlist entry that no longer matches a
refused send is itself a failure, so exemptions cannot outlive their reason.

Python is read as a syntax tree, including string literals that parse as
Python (the 12-03 snippet was a `python -c` string). Shell, Rust and
JavaScript are read by line patterns. Object-method sends on a recorded
child (`child.kill()`, `child.send_signal(...)`) and `pidfd` sends are
identity-bound and accepted; a `pidfd_open` of a refused target is refused.

Usage:
    python3 scripts/check_signal_targets.py
    python3 scripts/check_signal_targets.py --self-test

The scan judges this repository whatever git variables the caller
exported, because an ambient `GIT_DIR` used to point it at somebody
else's tree and answer clean. A file it can't read fails by name, one
bad byte doesn't exempt a file, and Python that mentions a send but
doesn't parse is a violation of its own rather than a skip, since the
syntax error was hiding exactly the send beside it.

Exit codes: 0 every send names a recorded process (or the self-test
passed), 1 the check failed, 2 a bad command line, which does no work.
"""

from __future__ import annotations

import argparse
import ast
import os
import re
import stat
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path

if sys.version_info >= (3, 11):
    import tomllib
else:  # Python 3.10: the tomli package provides the same API
    import tomli as tomllib

REPO_ROOT = Path(__file__).resolve().parent.parent
ALLOWLIST_PATH = REPO_ROOT / "validation" / "signal-targets.toml"

KIND_PARENT = "parent"
KIND_PID1 = "pid-1"
KIND_BROADCAST = "broadcast"
KIND_EXTERNAL = "external-pid"
KIND_UNPARSEABLE = "unparseable"


@dataclass(frozen=True)
class Violation:
    path: str
    line: int
    kind: str
    text: str

    def describe(self) -> str:
        if self.kind == KIND_UNPARSEABLE:
            return f"{self.path}:{self.line}: {self.kind}: {self.text}"
        return f"{self.path}:{self.line}: {self.kind}: signal target not recorded: {self.text}"


@dataclass(frozen=True)
class AllowEntry:
    file: str
    pattern: str
    reason: str


def is_test_or_script(path: str) -> bool:
    parts = Path(path).parts
    name = Path(path).name
    return (
        "tests" in parts
        or "test" in parts
        or name.startswith("test_")
        or name.endswith("_test.py")
        or parts[:1] == ("scripts",)
        or parts[:1] == ("cross",)
    )


# ---------------------------------------------------------------------------
# Python: syntax-tree analysis
# ---------------------------------------------------------------------------

_TAINT_PARENT = "parent"
_TAINT_EXTERNAL = "external"
_TAINT_CHILD = "child"


@dataclass
class _Env:
    taint: dict[str, frozenset[str]] = field(default_factory=dict)
    derived_from: dict[str, frozenset[str]] = field(default_factory=dict)

    def copy(self) -> _Env:
        return _Env(dict(self.taint), dict(self.derived_from))


def _expr_names(node: ast.AST) -> set[str]:
    return {n.id for n in ast.walk(node) if isinstance(n, ast.Name)}


def _is_getppid_call(node: ast.AST) -> bool:
    return (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr == "getppid"
    ) or (isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "getppid")


def _is_getpid_call(node: ast.AST) -> bool:
    return (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr == "getpid"
    )


_PROPAGATOR_CALLS = {"int", "str", "bytes", "float", "next", "cast"}


def _expr_taint(node: ast.AST, env: _Env) -> frozenset[str]:
    """Taints carried by an expression: parent-derived, external, or a recorded child.

    A generic call does not inherit its arguments' taint: `spawn(argv)` returns
    the pid it created, not the argv it was handed. Conversions (`int(x)`),
    method calls on a tainted object (`text.strip()`), and comprehensions
    over a tainted iterable do propagate.
    """
    if _is_getppid_call(node):
        return frozenset({_TAINT_PARENT})
    if isinstance(node, ast.Name):
        return env.taint.get(node.id, frozenset())
    if isinstance(node, ast.Attribute):
        if node.attr in {"environ", "argv"}:
            return frozenset({_TAINT_EXTERNAL})
        return _expr_taint(node.value, env)
    if isinstance(node, ast.Subscript):
        return _expr_taint(node.value, env)
    if isinstance(node, ast.Call):
        func = node.func
        if isinstance(func, ast.Attribute):
            if func.attr in {
                "read_text",
                "read_bytes",
                "read",
                "readline",
                "readlines",
                "readFileSync",
                "getenv",
            }:
                return frozenset({_TAINT_EXTERNAL})
            if func.attr == "Popen":
                return frozenset({_TAINT_CHILD})
            return _expr_taint(func.value, env)
        if isinstance(func, ast.Name):
            if func.id in {"open", "input"}:
                return frozenset({_TAINT_EXTERNAL})
            if func.id == "Popen":
                return frozenset({_TAINT_CHILD})
            if func.id in _PROPAGATOR_CALLS:
                taint: set[str] = set()
                for arg in node.args:
                    taint.update(_expr_taint(arg, env))
                return frozenset(taint)
            return frozenset()
        return frozenset()
    if isinstance(node, (ast.ListComp, ast.SetComp, ast.GeneratorExp)):
        taint = set()
        inner = env.copy()
        for generator in node.generators:
            iter_taint = _expr_taint(generator.iter, inner)
            taint.update(iter_taint)
            for name in _expr_names(generator.target):
                if iter_taint:
                    inner.taint[name] = iter_taint
        taint.update(_expr_taint(node.elt, inner))
        return frozenset(taint)
    if isinstance(node, ast.DictComp):
        taint = set()
        inner = env.copy()
        for generator in node.generators:
            iter_taint = _expr_taint(generator.iter, inner)
            taint.update(iter_taint)
            for name in _expr_names(generator.target):
                if iter_taint:
                    inner.taint[name] = iter_taint
        taint.update(_expr_taint(node.value, inner))
        return frozenset(taint)
    if isinstance(node, (ast.BinOp, ast.BoolOp, ast.IfExp, ast.JoinedStr, ast.Tuple, ast.List, ast.Starred)):
        taint = set()
        for child in ast.iter_child_nodes(node):
            if isinstance(child, ast.expr):
                taint.update(_expr_taint(child, env))
        return frozenset(taint)
    if isinstance(node, ast.FormattedValue):
        return _expr_taint(node.value, env)
    return frozenset()


def _constant_int(node: ast.AST) -> int | None:
    if isinstance(node, ast.Constant) and isinstance(node.value, int) and not isinstance(node.value, bool):
        return node.value
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
        inner = _constant_int(node.operand)
        return -inner if inner is not None else None
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.UAdd):
        return _constant_int(node.operand)
    return None


def _target_root(node: ast.AST) -> str | None:
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id in _PROPAGATOR_CALLS and node.args:
        return _target_root(node.args[0])
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        root = _target_root(node.value)
        return root if root is not None else node.attr
    if isinstance(node, ast.Subscript):
        return _target_root(node.value)
    return None


def _compare_mentions(node: ast.AST, roots: set[str], want_getppid: bool) -> bool:
    for sub in ast.walk(node):
        if isinstance(sub, ast.Compare):
            sides = [sub.left, *sub.comparators]
            for side in sides:
                if _expr_names(side) & roots:
                    return True
                if want_getppid and any(_is_getppid_call(n) for n in ast.walk(side)):
                    return True
    return False


@dataclass
class _Guard:
    roots: frozenset[str]
    getppid: bool

    def covers(self, node: ast.AST, env: _Env) -> bool:
        root = _target_root(node)
        roots = {root} if root else set()
        if root:
            roots.update(env.derived_from.get(root, ()))
            # Identity checks compare a value derived FROM the target (its
            # /proc cmdline, its start time) with a recorded value; a
            # comparison mentioning such a derived name covers the target.
            roots.update(
                name for name, derived in env.derived_from.items() if root in derived
            )
        if roots & self.roots:
            return True
        return self.getppid and _is_getppid_call(node)


def _guard_from_test(test: ast.AST) -> _Guard | None:
    roots: set[str] = set()
    getppid = False
    found = False
    for sub in ast.walk(test):
        if isinstance(sub, ast.Compare):
            found = True
            for side in [sub.left, *sub.comparators]:
                roots.update(_expr_names(side))
                if any(_is_getppid_call(n) for n in ast.walk(side)):
                    getppid = True
    return _Guard(frozenset(roots), getppid) if found else None


def _is_exit_statement(node: ast.stmt) -> bool:
    if isinstance(node, (ast.Raise, ast.Return)):
        return True
    if isinstance(node, ast.Expr) and isinstance(node.value, ast.Call):
        func = node.value.func
        return isinstance(func, ast.Attribute) and func.attr in {"exit", "_exit"}
    return False


class _PythonScanner:
    def __init__(self, path: str, line_offset: int = 0) -> None:
        self.path = path
        self.line_offset = line_offset
        self.violations: list[Violation] = []
        self.kill_names = {"kill", "killpg"}

    def _report(self, node: ast.AST, kind: str, text: str) -> None:
        line = self.line_offset + int(getattr(node, "lineno", 1))
        self.violations.append(Violation(self.path, line, kind, text.strip()[:160]))

    def scan_module(self, tree: ast.Module) -> list[Violation]:
        self._scan_block(tree.body, _Env(), [])
        return self.violations

    def _scan_block(self, stmts: list[ast.stmt], env: _Env, guards: list[_Guard]) -> None:
        active = list(guards)
        for stmt in stmts:
            self._scan_stmt(stmt, env, active)
            guard = self._early_exit_guard(stmt)
            if guard is not None:
                active.append(guard)

    def _early_exit_guard(self, stmt: ast.stmt) -> _Guard | None:
        """`if target != recorded: raise` (or an assert) guards what follows."""
        test: ast.AST | None = None
        if isinstance(stmt, ast.If) and any(_is_exit_statement(s) for s in stmt.body):
            test = stmt.test
            # Only a not-equal early exit proves equality afterwards; an
            # identity comparison proves the compared value was checked.
            if not any(isinstance(n, ast.Compare) for n in ast.walk(test)):
                return None
        elif isinstance(stmt, ast.Assert):
            test = stmt.test
        if test is None:
            return None
        return _guard_from_test(test)

    def _scan_stmt(self, stmt: ast.stmt, env: _Env, guards: list[_Guard]) -> None:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            child = env.copy()
            for arg in [*stmt.args.args, *stmt.args.kwonlyargs]:
                child.taint.pop(arg.arg, None)
            if stmt.args.vararg:
                child.taint.pop(stmt.args.vararg.arg, None)
            if stmt.args.kwarg:
                child.taint.pop(stmt.args.kwarg.arg, None)
            self._scan_block(stmt.body, child, [])
            return
        if isinstance(stmt, ast.ClassDef):
            self._scan_block(stmt.body, env.copy(), [])
            return
        if isinstance(stmt, ast.If):
            self._scan_expr(stmt.test, env, guards)
            guard = _guard_from_test(stmt.test)
            body_guards = [*guards, guard] if guard else guards
            self._scan_block(stmt.body, env.copy(), body_guards)
            self._scan_block(stmt.orelse, env.copy(), guards)
            return
        if isinstance(stmt, (ast.For, ast.AsyncFor)):
            self._scan_expr(stmt.iter, env, guards)
            self._scan_block(stmt.body, env.copy(), guards)
            self._scan_block(stmt.orelse, env.copy(), guards)
            return
        if isinstance(stmt, ast.While):
            self._scan_expr(stmt.test, env, guards)
            guard = _guard_from_test(stmt.test)
            self._scan_block(stmt.body, env.copy(), [*guards, guard] if guard else guards)
            self._scan_block(stmt.orelse, env.copy(), guards)
            return
        if isinstance(stmt, (ast.With, ast.AsyncWith)):
            for item in stmt.items:
                self._scan_expr(item.context_expr, env, guards)
            self._scan_block(stmt.body, env, guards)
            return
        if isinstance(stmt, ast.Try):
            self._scan_block(stmt.body, env, guards)
            for handler in stmt.handlers:
                self._scan_block(handler.body, env.copy(), guards)
            self._scan_block(stmt.orelse, env.copy(), guards)
            self._scan_block(stmt.finalbody, env, guards)
            return
        if isinstance(stmt, ast.Assign):
            self._scan_expr(stmt.value, env, guards)
            self._bind(stmt.targets, stmt.value, env)
            return
        if isinstance(stmt, ast.AnnAssign) and stmt.value is not None:
            self._scan_expr(stmt.value, env, guards)
            self._bind([stmt.target], stmt.value, env)
            return
        for node in ast.iter_child_nodes(stmt):
            if isinstance(node, ast.expr):
                self._scan_expr(node, env, guards)
            elif isinstance(node, ast.stmt):
                self._scan_stmt(node, env, guards)

    def _bind(self, targets: list[ast.expr], value: ast.expr, env: _Env) -> None:
        taint = _expr_taint(value, env)
        derived = frozenset(_expr_names(value))
        for target in targets:
            if isinstance(target, ast.Name):
                if taint:
                    env.taint[target.id] = taint
                else:
                    env.taint.pop(target.id, None)
                env.derived_from[target.id] = derived
            elif isinstance(target, (ast.Tuple, ast.List)) and isinstance(value, (ast.Tuple, ast.List)):
                for elt, val in zip(target.elts, value.elts, strict=False):
                    self._bind([elt], val, env)

    def _scan_expr(self, node: ast.AST, env: _Env, guards: list[_Guard]) -> None:
        if isinstance(node, ast.Call):
            self._check_call(node, env, guards)
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            self._scan_string(node, node.value)
        if isinstance(node, ast.JoinedStr):
            self._scan_joined_str(node)
        for child in ast.iter_child_nodes(node):
            if isinstance(child, ast.expr):
                self._scan_expr(child, env, guards)

    def _scan_string(self, node: ast.Constant, text: str) -> None:
        if "kill" not in text and "$PPID" not in text and "pidfd" not in text:
            return
        offset = self.line_offset + int(getattr(node, "lineno", 1)) - 1
        try:
            tree = ast.parse(text)
        except (SyntaxError, ValueError):
            tree = None
        if tree is not None and any(isinstance(n, ast.Call) for n in ast.walk(tree)):
            sub = _PythonScanner(self.path, line_offset=offset)
            sub.kill_names = set(self.kill_names)
            found = sub.scan_module(tree)
            self.violations.extend(found)
            # A JavaScript snippet can parse as a Python expression while
            # carrying a send only the line patterns name (`process.ppid`).
            # Python-classifiable snippets (including guarded sends the AST
            # accepted) never fall through: the syntax tree already judged
            # them, and a line pattern would override its guard logic.
            if found or not any(
                marker in text for marker in ("process.ppid", "$PPID", "::kill", "parent_id()")
            ):
                return
        for index, line_text in enumerate(text.splitlines()):
            if not re.search(r"(^|\s|[;&|(])kill\b|::kill(?:pg)?\(|process\.kill\(|os\.kill\(", line_text):
                continue
            for kind in _line_violations(
                line_text, guarded=False, test_or_script=is_test_or_script(self.path)
            ):
                self.violations.append(
                    Violation(self.path, offset + index + 1, kind, line_text.strip()[:160])
                )

    def _scan_joined_str(self, node: ast.JoinedStr) -> None:
        parts: list[str] = []
        for value in node.values:
            if isinstance(value, ast.Constant) and isinstance(value.value, str):
                parts.append(value.value)
            else:
                parts.append("_fstring_value")
        template = "".join(parts)
        if "kill" not in template and "$PPID" not in template and "pidfd" not in template:
            return
        offset = self.line_offset + int(getattr(node, "lineno", 1)) - 1
        try:
            tree = ast.parse(template)
        except (SyntaxError, ValueError):
            return
        sub = _PythonScanner(self.path, line_offset=offset)
        sub.kill_names = set(self.kill_names)
        self.violations.extend(sub.scan_module(tree))

    def _guarded(self, target: ast.AST, env: _Env, guards: list[_Guard]) -> bool:
        return any(guard.covers(target, env) for guard in guards)

    def _check_kill_argv(self, node: ast.Call, env: _Env, guards: list[_Guard]) -> None:
        """A `kill` command spawned through subprocess is a send like any other."""
        argv = node.args[0]
        if not isinstance(argv, (ast.List, ast.Tuple)) or not argv.elts:
            return
        program = argv.elts[0]
        if not (
            isinstance(program, ast.Constant)
            and isinstance(program.value, str)
            and program.value.rsplit("/", 1)[-1] == "kill"
        ):
            return
        targets_only = False
        for position, element in enumerate(argv.elts[1:], start=1):
            if isinstance(element, ast.Constant) and isinstance(element.value, str):
                if element.value == "--":
                    targets_only = True
                    continue
                if (
                    element.value.startswith("-")
                    and not targets_only
                    and not (element.value == "-1" and position == len(argv.elts) - 1)
                ):
                    continue
                if element.value in {"$PPID", "${PPID}"}:
                    if not self._guarded(element, env, guards):
                        self._report(node, KIND_PARENT, ast.unparse(node)[:160])
                    continue
                constant = int(element.value) if element.value.lstrip("-").isdecimal() else None
                if constant == 1:
                    self._report(node, KIND_PID1, ast.unparse(node)[:160])
                elif constant in (-1, 0):
                    self._report(node, KIND_BROADCAST, ast.unparse(node)[:160])
                continue
            self._check_target(node, element, env, guards)

    def _check_call(self, node: ast.Call, env: _Env, guards: list[_Guard]) -> None:
        func = node.func
        name: str | None = None
        if isinstance(func, ast.Attribute):
            name = func.attr
        elif isinstance(func, ast.Name):
            name = func.id
        if name in {"run", "Popen", "call", "check_call", "check_output"} and node.args:
            self._check_kill_argv(node, env, guards)
        if name == "pidfd_open" and node.args:
            # Opening a pidfd sends nothing, but binding one to the parent,
            # pid 1 or every process arms a later identity-bound send at the
            # same refused target. An external pid is not refused here: the
            # send through its pidfd is identity-bound, and authentication
            # of that process instance is the caller's recorded check.
            self._check_target(node, node.args[0], env, guards, include_external=False)
            return
        if name not in self.kill_names or not node.args:
            return
        if len(node.args) >= 2 and _constant_int(node.args[1]) == 0:
            return  # signal 0 is an existence probe; it delivers nothing
        # Object-method sends on a recorded child are identity-bound:
        # `child.kill()` has no target argument (handled above), and
        # `os.kill(child.pid, ...)` targets a recorded pid attribute.
        target = node.args[0]
        if isinstance(target, ast.Attribute) and target.attr == "pid":
            return
        self._check_target(node, target, env, guards)

    def _check_target(
        self,
        node: ast.Call,
        target: ast.AST,
        env: _Env,
        guards: list[_Guard],
        *,
        include_external: bool = True,
    ) -> None:
        if _is_getpid_call(target):
            return
        if self._guarded(target, env, guards):
            return
        text = ast.unparse(node) if hasattr(ast, "unparse") else "kill(...)"
        constant = _constant_int(target)
        if constant is not None:
            if constant == 1:
                self._report(node, KIND_PID1, text)
            elif constant in (-1, 0):
                self._report(node, KIND_BROADCAST, text)
            return
        if _is_getppid_call(target):
            self._report(node, KIND_PARENT, text)
            return
        taint = _expr_taint(target, env)
        if _TAINT_PARENT in taint:
            self._report(node, KIND_PARENT, text)
        elif include_external and _TAINT_EXTERNAL in taint and is_test_or_script(self.path):
            self._report(node, KIND_EXTERNAL, text)


def scan_python_text(text: str, path: str) -> list[Violation]:
    try:
        tree = ast.parse(text, filename=path)
    except (SyntaxError, ValueError) as error:
        # Python 3.10 and 3.11 report a null byte as a ValueError (#700).
        # Only files that mention kill or pidfd reach here, so a syntax
        # error isn't an innocent template: it's a send the checker
        # couldn't judge, and it used to pass in silence.
        return [Violation(
            path, getattr(error, "lineno", None) or 1, KIND_UNPARSEABLE,
            "Python that mentions a signal send doesn't parse, so its "
            f"sends can't be judged: {getattr(error, 'msg', error)}")]
    scanner = _PythonScanner(path)
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom) and node.module == "os":
            for alias in node.names:
                if alias.name in {"kill", "killpg"}:
                    scanner.kill_names.add(alias.asname or alias.name)
    return scanner.scan_module(tree)


# ---------------------------------------------------------------------------
# Shell / Rust / JavaScript: line patterns
# ---------------------------------------------------------------------------

_LINE_PATTERNS: tuple[tuple[str, re.Pattern[str]], ...] = (
    (KIND_PARENT, re.compile(r"\bkill\b[^\n]*(\$PPID|\$\{PPID\})")),
    (KIND_PARENT, re.compile(r"\bkill(?:pg)?\s*\([^\n]*getppid\s*\(")),
    (KIND_PARENT, re.compile(r"getppid\s*\(\s*\)[^\n]*\bkill\b")),
    (KIND_PARENT, re.compile(r"process\.kill\s*\(\s*process\.ppid")),
    (KIND_PARENT, re.compile(r"\bkill(?:pg)?\s*\([^\n]*parent_id\s*\(\)")),
    (KIND_PARENT, re.compile(r"\bkill(?:pg)?\s*\([^\n]*\bppid\b")),
    (KIND_PID1, re.compile(r"\bkill(?:pg)?\s*\(\s*1\s*[,)]")),
    (KIND_PID1, re.compile(r"\bkill\s+(?:-\w+\s+)*1(?:\s|$)")),
    (KIND_PID1, re.compile(r"process\.kill\s*\(\s*1\s*[,)]")),
    (KIND_PID1, re.compile(r"Pid::from_raw\(\s*1\s*\)[^\n]*\bkill\b|\bkill\b[^\n]*Pid::from_raw\(\s*1\s*\)")),
    (KIND_BROADCAST, re.compile(r"\bkill(?:pg)?\s*\(\s*-1\s*[,)]")),
    (KIND_BROADCAST, re.compile(r"\bkill\s+(?:-\w+\s+)*-1(?:\s|$)")),
    (KIND_BROADCAST, re.compile(r"\bkill(?:pg)?\s*\(\s*0\s*[,)]")),
    (KIND_BROADCAST, re.compile(r"process\.kill\s*\(\s*-1\s*[,)]")),
    (KIND_BROADCAST, re.compile(r"Pid::from_raw\(\s*-1\s*\)[^\n]*\bkill\b|\bkill\b[^\n]*Pid::from_raw\(\s*-1\s*\)")),
    (KIND_EXTERNAL, re.compile(r"\bkill\b[^\n]*\$\(\s*cat\b")),
)

# `kill -TERM -12345` with procps 4 signals `-1`: its option parser takes the
# first digit alone (#698 kill-minus-one). A computed group needs `--` first.
# Read on the raw line, since the target sits in quotes as often as not.
_UNSEPARATED_GROUP = re.compile(
    r"""\bkill\s+-(?:s\s+)?\w+\s+["']?-[$\{]"""
    r"""|\.args\(\s*&?\[\s*(?:"-[A-Z0-9]+"|signal|sig)\s*,\s*&?format!\(\s*"-\{"""
    r"""|["']kill["']\s*,\s*["']-[A-Z0-9]+["']\s*,\s*f["']-\{"""
)

_GUARD_LINE = re.compile(
    r"(getppid\s*\(\)|SYS_getppid\s*\)?|process\.ppid|\$PPID|parent_id\s*\(\))\s*(==|!=)|(==|!=)[^\n]*(getppid\s*\(\)|SYS_getppid|process\.ppid|\$PPID|parent_id\s*\()"
)

_QUOTED = re.compile(r'"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'')

_EXTERNAL_ASSIGN = re.compile(
    r"^\s*(?:let\s+(?:mut\s+)?|const\s+|var\s+|local\s+)?([A-Za-z_$][\w$]*)\s*(?::[^=]+)?=\s*[^\n]*(\$\(\s*cat\b|readFileSync|read_to_string|fs::read\b|\bread\b)"
)


def _line_violations(line: str, *, guarded: bool, test_or_script: bool) -> list[str]:
    # Constant-target patterns run on the line with quoted strings removed,
    # so a message naming `kill(0, SIGTERM)` is not read as a send. Parent
    # patterns also run on the raw line, so an embedded snippet in a string
    # (`os.kill(os.getppid(), ...)`) is still refused.
    kinds: list[str] = []
    # Every pattern in _LINE_PATTERNS spells `kill` (the self-test holds them
    # to it), so a line without the word is not tried against each of them.
    if "kill" not in line:
        return [KIND_BROADCAST] if _UNSEPARATED_GROUP.search(line) else kinds
    code_line = _QUOTED.sub('""', line)
    for kind, pattern in _LINE_PATTERNS:
        if kind == KIND_EXTERNAL and not test_or_script:
            continue
        if kind in (KIND_PARENT, KIND_BROADCAST) and guarded:
            continue
        haystacks = (line, code_line) if kind in (KIND_PARENT, KIND_EXTERNAL) else (code_line,)
        if any(pattern.search(haystack) for haystack in haystacks):
            kinds.append(kind)
    if _UNSEPARATED_GROUP.search(line):
        kinds.append(KIND_BROADCAST)
    return kinds


def scan_lines_text(text: str, path: str) -> list[Violation]:
    violations: list[Violation] = []
    # A guard comparison covers the block it opens: sends indented deeper
    # than the guard line. Dedenting to the guard's level ends it, so one
    # guarded send cannot licence a later unguarded one in the same file.
    guard_indent: int | None = None
    external_names: set[str] = set()
    compared_names: set[str] = set()
    test_or_script = is_test_or_script(path)
    for index, raw_line in enumerate(text.splitlines(), start=1):
        stripped = raw_line.strip()
        if stripped.startswith(("//", "#", "*", "/*")):
            continue
        line = raw_line.split("//", 1)[0] if "://" not in raw_line else raw_line
        indent = len(raw_line) - len(raw_line.lstrip())
        if guard_indent is not None and stripped and indent <= guard_indent:
            guard_indent = None
        if _GUARD_LINE.search(line):
            guard_indent = indent
        guarded = guard_indent is not None and indent >= guard_indent
        for match in re.finditer(r"([A-Za-z_$][\w$]*)\s*==|==\s*([A-Za-z_$][\w$]*)", line):
            compared_names.update(g for g in match.groups() if g)
        assign = _EXTERNAL_ASSIGN.search(line)
        if assign:
            external_names.add(assign.group(1))
        for kind in _line_violations(line, guarded=guarded, test_or_script=test_or_script):
            violations.append(Violation(path, index, kind, stripped[:160]))
        if test_or_script and "kill" in line:
            for name in sorted(external_names):
                if name in compared_names:
                    continue
                if re.search(rf"\bkill\s*\(\s*{re.escape(name)}\b", line) or re.search(
                    rf"\bkill\s+(?:-\w+\s+)*\${re.escape(name)}\b", line
                ):
                    violations.append(Violation(path, index, KIND_EXTERNAL, stripped[:160]))
                    break
    return violations


# ---------------------------------------------------------------------------
# Repository scan and allowlist
# ---------------------------------------------------------------------------

_PYTHON_SUFFIXES = {".py"}
_LINE_SUFFIXES = {".sh", ".bash", ".rs", ".js", ".mjs", ".cjs", ".ts", ".tsx"}


def _classify(path: str, text: str) -> str | None:
    suffix = Path(path).suffix
    if suffix in _PYTHON_SUFFIXES:
        return "python"
    if suffix in _LINE_SUFFIXES:
        return "lines"
    first = text.splitlines()[0] if text.splitlines() else ""
    if first.startswith("#!"):
        if "python" in first:
            return "python"
        if any(shell in first for shell in ("sh", "bash", "node")):
            return "lines"
    return None


def scan_text(text: str, path: str) -> list[Violation]:
    # Every refused send names kill (an aliased import still spells
    # it) or pidfd_open, so other files cannot violate; parsing the
    # whole tree cost 65 CPU seconds and timed out under gate load.
    if "kill" not in text and "pidfd" not in text:
        return []
    kind = _classify(path, text)
    if kind == "python":
        unseparated = [
            Violation(path, index, KIND_BROADCAST, line.strip()[:160])
            for index, line in enumerate(text.splitlines(), start=1)
            if not line.lstrip().startswith("#") and _UNSEPARATED_GROUP.search(line)
        ]
        return scan_python_text(text, path) + unseparated
    if kind == "lines":
        return scan_lines_text(text, path)
    return []


def _clean_git_env() -> dict[str, str]:
    """The caller's environment without git location/config variables."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["GIT_CONFIG_GLOBAL"] = "/dev/null"
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    return env


def _error_text(error: OSError) -> str:
    if error.errno is not None and error.strerror:
        return f"[Errno {error.errno}] {error.strerror}"
    return error.strerror or str(error)


def _scanned_text(path: Path, name: str) -> str | None:
    """The text to judge, or None for a deletion or a submodule.

    Everything else has to be readable. The open doesn't block, so a
    tracked file replaced by a FIFO refuses by name instead of hanging
    the gate, and bad bytes decode as replacements rather than
    exempting the file that carries them.
    """
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    except OSError as error:
        raise SystemExit(
            f"check-signal-targets: {name}: can't be scanned: {_error_text(error)}")
    if stat.S_ISDIR(info.st_mode):
        return None
    if stat.S_ISLNK(info.st_mode):
        try:
            target = path.stat()
        except FileNotFoundError:
            return os.readlink(path)
        except OSError as error:
            raise SystemExit(
                f"check-signal-targets: {name}: can't be scanned: {_error_text(error)}")
        if stat.S_ISDIR(target.st_mode):
            return None
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
    except FileNotFoundError:
        return None
    except OSError as error:
        raise SystemExit(
            f"check-signal-targets: {name}: can't be scanned: {_error_text(error)}")
    try:
        opened = os.fstat(descriptor)
        if stat.S_ISDIR(opened.st_mode):
            return None
        if not stat.S_ISREG(opened.st_mode):
            raise SystemExit(
                f"check-signal-targets: {name}: not a regular file, so it "
                "can't be scanned")
        chunks: list[bytes] = []
        while chunk := os.read(descriptor, 1 << 20):
            chunks.append(chunk)
    except OSError as error:
        raise SystemExit(
            f"check-signal-targets: {name}: can't be scanned: {_error_text(error)}")
    finally:
        os.close(descriptor)
    return b"".join(chunks).decode("utf-8", errors="replace")


def repo_files() -> list[str]:
    names: set[str] = set()
    for argv in (
        ("git", "ls-files", "-z"),
        ("git", "ls-files", "--others", "--exclude-standard", "-z"),
    ):
        try:
            done = subprocess.run(argv, cwd=REPO_ROOT, capture_output=True,
                                  check=False, env=_clean_git_env())
        except OSError as error:
            raise SystemExit(f"check-signal-targets: git can't run: {_error_text(error)}")
        if done.returncode != 0:
            raise SystemExit(f"check-signal-targets: `{' '.join(argv)}` failed:\n"
                             + done.stderr.decode("utf-8", errors="replace").strip())
        names.update(name for name in
                     done.stdout.decode("utf-8", errors="surrogateescape").split("\0")
                     if name)
    return sorted(names)


def load_allowlist(path: Path = ALLOWLIST_PATH) -> list[AllowEntry]:
    text = _scanned_text(path, str(path))
    if text is None:
        raise SystemExit(f"check-signal-targets: cannot read {path}: it isn't a file")
    try:
        raw = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise SystemExit(f"check-signal-targets: cannot read {path}: {error}") from error
    if set(raw) - {"allow"}:
        raise SystemExit(
            "check-signal-targets: the allowlist holds keys besides 'allow': "
            + ", ".join(sorted(set(raw) - {"allow"})))
    allowed = raw.get("allow", [])
    if not isinstance(allowed, list):
        raise SystemExit("check-signal-targets: 'allow' must be a list of tables")
    entries: list[AllowEntry] = []
    seen: set[tuple[str, str]] = set()
    for index, item in enumerate(allowed):
        if not isinstance(item, dict):
            raise SystemExit(f"check-signal-targets: allow[{index}] must be a table")
        file = item.get("file")
        pattern = item.get("pattern")
        reason = item.get("reason")
        if not all(isinstance(v, str) and v for v in (file, pattern, reason)):
            raise SystemExit(
                f"check-signal-targets: allow[{index}] needs non-empty file, pattern and reason"
            )
        assert isinstance(file, str) and isinstance(pattern, str) and isinstance(reason, str)
        if set(item) - {"file", "pattern", "reason"}:
            raise SystemExit(
                f"check-signal-targets: allow[{index}] holds keys besides "
                "file, pattern and reason")
        if Path(file).is_absolute() or ".." in Path(file).parts:
            raise SystemExit(
                f"check-signal-targets: allow[{index}] file {file} isn't a "
                "path inside the repository")
        if (file, pattern) in seen:
            raise SystemExit(
                f"check-signal-targets: allow[{index}] repeats an earlier "
                "entry, so neither one can go stale on its own")
        seen.add((file, pattern))
        if not (REPO_ROOT / file).is_file():
            raise SystemExit(f"check-signal-targets: allow[{index}] names missing file {file}")
        entries.append(AllowEntry(file, pattern, reason))
    return entries


def apply_allowlist(
    violations: list[Violation], entries: list[AllowEntry]
) -> tuple[list[Violation], list[AllowEntry]]:
    remaining: list[Violation] = []
    used: set[int] = set()
    for violation in violations:
        matched = False
        for index, entry in enumerate(entries):
            if entry.file == violation.path and entry.pattern in violation.text:
                used.add(index)
                matched = True
        if not matched:
            remaining.append(violation)
    stale = [entry for index, entry in enumerate(entries) if index not in used]
    return remaining, stale


def check_repo() -> int:
    violations: list[Violation] = []
    for name in repo_files():
        text = _scanned_text(REPO_ROOT / name, name)
        if text is None:
            continue
        violations.extend(scan_text(text, name))
    entries = load_allowlist()
    remaining, stale = apply_allowlist(violations, entries)
    failed = False
    for violation in remaining:
        print(f"check-signal-targets: {violation.describe()}", file=sys.stderr)
        failed = True
    for entry in stale:
        print(
            f"check-signal-targets: stale allowlist entry for {entry.file} "
            f"(pattern {entry.pattern!r} matches no refused send; remove it)",
            file=sys.stderr,
        )
        failed = True
    if failed:
        return 1
    print(
        f"check-signal-targets: ok ({len(violations)} allowlisted send(s), "
        f"{len(entries)} allowlist entries)"
    )
    return 0


# ---------------------------------------------------------------------------
# Self-test
# ---------------------------------------------------------------------------


def _sample_kinds(text: str, path: str) -> list[str]:
    return [v.kind for v in scan_text(text, path)]


def self_test() -> int:
    bad: list[tuple[str, str, str, str]] = [
        (
            "12-03 snippet",
            "import os, signal\nos.kill(os.getppid(), signal.SIGTERM)\n",
            "py/tests/test_sample.py",
            KIND_PARENT,
        ),
        (
            "12-03 snippet in a python -c string",
            'SNIPPET = "import os, signal; os.kill(os.getppid(), signal.SIGTERM)"\n',
            "py/tests/test_sample.py",
            KIND_PARENT,
        ),
        (
            "parent through a variable",
            "import os, signal\nparent = os.getppid()\nos.kill(parent, signal.SIGTERM)\n",
            "py/tests/test_sample.py",
            KIND_PARENT,
        ),
        ("kill $PPID in shell", "kill $PPID\n", "scripts/sample.sh", KIND_PARENT),
        (
            "signal to pid 1",
            "import os, signal\nos.kill(1, signal.SIGTERM)\n",
            "py/tests/test_sample.py",
            KIND_PID1,
        ),
        (
            "signal to every process",
            "import os, signal\nos.kill(-1, signal.SIGTERM)\n",
            "py/tests/test_sample.py",
            KIND_BROADCAST,
        ),
        (
            "pid read from a file",
            "import os, signal\nfrom pathlib import Path\n"
            "pid = int(Path('child.pid').read_text())\nos.kill(pid, signal.SIGTERM)\n",
            "py/tests/test_sample.py",
            KIND_EXTERNAL,
        ),
        (
            "pid read from the environment",
            "import os, signal\npid = int(os.environ['TARGET_PID'])\nos.kill(pid, signal.SIGTERM)\n",
            "py/tests/test_sample.py",
            KIND_EXTERNAL,
        ),
        (
            "rust parent signal",
            "unsafe { libc::kill(libc::getppid(), libc::SIGTERM) };\n",
            "rs/sample/src/lib.rs",
            KIND_PARENT,
        ),
        (
            "javascript parent signal",
            "process.kill(process.ppid, 'SIGTERM');\n",
            "vibe-talk/sample.js",
            KIND_PARENT,
        ),
        (
            "pidfd_open of the parent",
            "import os\nfd = os.pidfd_open(os.getppid())\n",
            "py/tests/test_sample.py",
            KIND_PARENT,
        ),
        (
            "kill command through subprocess",
            "import os, subprocess\nsubprocess.run(['kill', str(os.getppid())])\n",
            "py/tests/test_sample.py",
            KIND_PARENT,
        ),
        (
            "rust killpg of the parent",
            "unsafe { libc::killpg(libc::getppid(), libc::SIGTERM) };\n",
            "rs/sample/src/lib.rs",
            KIND_PARENT,
        ),
        (
            "rust send after a dedented guard",
            "if libc::getppid() == recorded {\n    ok();\n}\nlibc::kill(libc::getppid(), 15);\n",
            "rs/sample/src/lib.rs",
            KIND_PARENT,
        ),
        (
            "rust kill program with a group and no separator",
            'Command::new("kill")\n    .args(["-TERM", &format!("-{}", pgid)])\n',
            "rs/sample/src/lib.rs",
            KIND_BROADCAST,
        ),
        (
            "shell kill of a group with no separator",
            'kill ' + '-TERM "-$group"\n',
            "scripts/sample.sh",
            KIND_BROADCAST,
        ),
        (
            "python kill program with a group and no separator",
            "import subprocess\nsubprocess.run(['kill', " + "'-KILL', f'-{pgid}'])\n",
            "py/tests/test_sample.py",
            KIND_BROADCAST,
        ),
    ]
    for label, text, path, kind in bad:
        kinds = _sample_kinds(text, path)
        if kind not in kinds:
            print(f"self-test FAIL: {label}: expected {kind}, got {kinds}", file=sys.stderr)
            return 1

    good: list[tuple[str, str, str]] = [
        (
            "guarded parent send",
            "import os, signal\n"
            "def send(recorded):\n"
            "    if os.getppid() == recorded:\n"
            "        os.kill(os.getppid(), signal.SIGTERM)\n",
            "py/tests/test_sample.py",
        ),
        (
            "early-exit guarded parent send",
            "import os, signal\n"
            "def send(recorded):\n"
            "    if os.getppid() != recorded:\n"
            "        raise AssertionError('reparented')\n"
            "    os.kill(os.getppid(), signal.SIGTERM)\n",
            "py/tests/test_sample.py",
        ),
        (
            "recorded child send",
            "import os, signal, subprocess, sys\n"
            "child = subprocess.Popen([sys.executable, '-c', 'pass'])\n"
            "os.kill(child.pid, signal.SIGTERM)\n",
            "py/tests/test_sample.py",
        ),
        (
            "recorded child object send",
            "import subprocess, sys\n"
            "child = subprocess.Popen([sys.executable, '-c', 'pass'])\n"
            "child.kill()\n",
            "py/tests/test_sample.py",
        ),
        (
            "identity-checked marker pid",
            "import os, signal\nfrom pathlib import Path\n"
            "def stop(marker, recorded_start):\n"
            "    pid = int(marker.read_text())\n"
            "    identity = process_identity(pid)\n"
            "    if identity is not None and identity[2] == recorded_start:\n"
            "        os.killpg(identity[1], signal.SIGKILL)\n",
            "py/tests/test_sample.py",
        ),
        (
            "self signal",
            "import os, signal\nos.kill(os.getpid(), signal.SIGTERM)\n",
            "py/tests/test_sample.py",
        ),
        (
            "getppid comparison without a send",
            "import os\nassert os.getppid() == 4242\n",
            "py/tests/test_sample.py",
        ),
        (
            "rust guarded parent send",
            "if libc::getppid() == recorded {\n    libc::kill(libc::getppid(), 15);\n}\n",
            "rs/sample/src/lib.rs",
        ),
        (
            "rust kill program with a separated group",
            'Command::new("kill")\n    .args(["-TERM", "--", &format!("-{}", pgid)])\n',
            "rs/sample/src/lib.rs",
        ),
        (
            "shell kill of a separated group",
            'kill -TERM -- "-$group"\n',
            "scripts/sample.sh",
        ),
        (
            "signal 0 existence probe of a file pid",
            "import os\nfrom pathlib import Path\n"
            "pid = int(Path('child.pid').read_text())\nos.kill(pid, 0)\n",
            "py/tests/test_sample.py",
        ),
    ]
    for label, text, path in good:
        kinds = _sample_kinds(text, path)
        if kinds:
            print(f"self-test FAIL: {label}: expected no violation, got {kinds}", file=sys.stderr)
            return 1

    # The unguarded twin of the guarded sample must refuse: the guard, not
    # the target spelling, is what accepts the send.
    twin = _sample_kinds(
        "import os, signal\n"
        "def send(recorded):\n"
        "    os.kill(os.getppid(), signal.SIGTERM)\n",
        "py/tests/test_sample.py",
    )
    if KIND_PARENT not in twin:
        print("self-test FAIL: unguarded twin was accepted", file=sys.stderr)
        return 1

    # Allowlist: the namespace pid-1 send is accepted only in its named file,
    # and an entry matching nothing is stale.
    entries = [AllowEntry("py/tests/test_pid_namespace_init.py", "os.kill(1", "namespace")]
    violations = scan_text(
        "import os, signal\nos.kill(1, signal.SIGTERM)\n", "py/tests/test_pid_namespace_init.py"
    )
    remaining, stale = apply_allowlist(violations, entries)
    if remaining or stale:
        print(f"self-test FAIL: allowlist did not accept its send: {remaining} {stale}", file=sys.stderr)
        return 1
    violations = scan_text("import os, signal\nos.kill(1, signal.SIGTERM)\n", "py/tests/test_other.py")
    remaining, stale = apply_allowlist(violations, entries)
    if not remaining or not stale:
        print("self-test FAIL: allowlist leaked to another file or hid staleness", file=sys.stderr)
        return 1

    # Lines without the word are skipped, so a pattern that does not need it
    # would never be tried there.
    wordless = [pattern.pattern for _, pattern in _LINE_PATTERNS if "kill" not in pattern.pattern]
    if wordless:
        print(f"self-test FAIL: line patterns without the word kill: {wordless}", file=sys.stderr)
        return 1

    print("check-signal-targets --self-test: PASSED")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true", help="prove the guard can fail")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    return check_repo()


if __name__ == "__main__":
    raise SystemExit(main())
