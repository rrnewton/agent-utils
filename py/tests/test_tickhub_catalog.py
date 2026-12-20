"""The common health-check catalog (#3332): expansion and honest gates."""

from __future__ import annotations

import os
import stat
import subprocess
from pathlib import Path

import pytest
from tick_hub.io import TickConfigError, config_from_json, config_from_yaml
from tick_hub.model import EmitKind

CONFIG = """
checks:
  - {use: btrfs-metadata, mount: /data}
  - {use: eden-checkouts, max: 5}
  - {use: bridge-health, registry: /r/.agentctl, bridge_state: /s/bridge}
  - {use: agent-watch, registry: /r/.agentctl}
  - {use: slot-orphans, project_root: /r}
  - {use: vibe-talk-ready, url: "https://host:8422/readyz"}
  - use: disk-nested-images
    checker: /skills/check.py
    teams: {agent-utils: /r}
"""


def _run(cmd: str, env: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", "-c", cmd], capture_output=True, text=True,
        env={**os.environ, **(env or {})}, check=False, timeout=30,
    )


def _fake(directory: Path, name: str, body: str) -> dict[str, str]:
    tool = directory / name
    tool.write_text("#!/bin/sh\n" + body, encoding="utf-8")
    tool.chmod(tool.stat().st_mode | stat.S_IXUSR)
    return {"PATH": f"{directory}:{os.environ['PATH']}"}


def test_one_line_by_name_expands_into_reminders() -> None:
    config = config_from_yaml(CONFIG)
    assert [r.name for r in config.reminders] == [
        "btrfs-metadata", "eden-checkouts", "bridge-health", "agent-watch",
        "slot-orphans", "vibe-talk-ready", "disk-nested-images",
    ]
    assert all(r.gate and r.gate.capture and r.max_duration_secs for r in config.reminders)
    # Disk is a reporter, never an alarm it can't support (#3330).
    disk = config.reminders[-1]
    assert disk.emit.kind is EmitKind.ACTION  # notes never deliver
    assert "report only, not enforcement" in disk.emit.title
    assert all(r.emit.kind is EmitKind.ACTION for r in config.reminders)


@pytest.mark.parametrize(
    "text,match",
    [
        ('{"checks":[{"use":"nope"}]}', "unknown check"),
        ('{"checks":[{"use":"eden-checkouts","surprise":1}]}', "unknown field"),
        ('{"checks":[{"use":"btrfs-metadata","mount":"/data","warn_pct":100}]}', "warn_pct"),
        ('{"checks":[{"use":"bridge-health"}]}', "registry"),
        ('{"checks":[{"use":"disk-nested-images","checker":"/c.py"}]}', "teams"),
        ('{"checks":[{"use":"eden-checkouts"},{"use":"eden-checkouts"}]}', "unique"),
    ],
)
def test_bad_activation_refuses_by_name(text: str, match: str) -> None:
    with pytest.raises(TickConfigError, match=match):
        config_from_json(text)


@pytest.mark.parametrize("used,expected", [(749, 1), (750, 0), (1000, 0)])
def test_btrfs_threshold_boundary(tmp_path: Path, used: int, expected: int) -> None:
    reminder = config_from_yaml(CONFIG).reminders[0]
    assert reminder.gate
    env = _fake(tmp_path, "btrfs", f"""cat <<'EOF'
    Free (estimated):             107374182400
Metadata,DUP: Size:1000, Used:{used}
EOF
""")
    result = _run(reminder.gate.cmd, env)
    assert result.returncode == expected, result.stdout + result.stderr
    assert "metadata_pct=" in result.stdout


def test_could_not_check_is_no_result_never_healthy(tmp_path: Path) -> None:
    config = config_from_yaml(CONFIG)
    btrfs, bridge = config.reminders[0], config.reminders[2]
    assert btrfs.gate and bridge.gate
    assert _run(btrfs.gate.cmd, _fake(tmp_path, "btrfs", "exit 2\n")).returncode == 75
    # A usage error from agentctl isn't a bridge verdict.
    for body, expected in (("echo usage; exit 2\n", 75), ("echo DOWN; exit 1\n", 0),
                           ("echo OK; exit 0\n", 1)):
        _fake(tmp_path, "agentctl", body)
        cmd = bridge.gate.cmd.replace("'agentctl'", f"'{tmp_path}/agentctl'", 1)
        assert _run(cmd).returncode == expected


def test_disk_reporter_judges_json_not_the_always_zero_exit(tmp_path: Path) -> None:
    checker = tmp_path / "check.py"
    checker.write_text(
        'import json; print(json.dumps({"teams":[{"team":"a","gaps":["no image"]}],"gaps":[]}))\n',
        encoding="utf-8",
    )
    config = config_from_json(
        '{"checks":[{"use":"disk-nested-images","checker":"'
        + str(checker) + '","teams":{"a":"/r"}}]}'
    )
    gate = config.reminders[0].gate
    assert gate
    result = _run(gate.cmd)
    assert result.returncode == 0
    assert "gaps=1" in result.stdout
    checker.write_text("print('not json')\n", encoding="utf-8")
    assert _run(gate.cmd).returncode == 75

@pytest.mark.parametrize("body", [
    'import json; print(json.dumps({"teams":[]}))',
    'import json; print(json.dumps({"teams":[{"team":"a"}]}))',
    'import json,sys; print(json.dumps({"teams":[{"team":"a","gaps":[]}]})); sys.exit(3)',
    'import json; print(json.dumps({"teams":[{"team":"other","gaps":[]}]}))',
    'import json; print(json.dumps({"teams":"a"}))',
])
def test_malformed_disk_json_never_reads_compliant(tmp_path: Path, body: str) -> None:
    checker = tmp_path / "check.py"; checker.write_text(body + "\n", encoding="utf-8")
    config = config_from_json('{"checks":[{"use":"disk-nested-images","checker":"'
        + str(checker) + '","teams":{"a":"~/work/a"}}]}')
    gate = config.reminders[0].gate; assert gate
    assert "~/work" not in gate.cmd
    result = _run(gate.cmd)
    assert result.returncode == 75 and "summary=could-not-check" in result.stdout


def test_broken_dependencies_are_no_result(tmp_path: Path) -> None:
    config = config_from_yaml(CONFIG)
    for index in (3, 4):
        gate = config.reminders[index].gate; assert gate
        _fake(tmp_path, "tool", "echo broken; exit 2\n")
        cmd = gate.cmd.replace("'agentctl'", f"'{tmp_path}/tool'", 1).replace(
            "'wrkslots'", f"'{tmp_path}/tool'", 1)
        result = _run(cmd)
        assert result.returncode == 75 and "summary=could-not-check" in result.stdout

def test_wrapper_constants_match_across_editions() -> None:
    import re
    root = Path(__file__).resolve().parents[2]
    python = (root / "py/tick_hub/io.py").read_text(encoding="utf-8")
    rust = (root / "rs/tick-hub/src/io.rs").read_text(encoding="utf-8")
    for name in ("EXTERNAL", "BTRFS", "EDEN", "DISK"):
        left = re.search(rf'_CATALOG_{name} = r"""(.*?)"""', python, re.S)
        right = re.search(rf'const CATALOG_{name}: &str = r#"(.*?)"#;', rust, re.S)
        assert left and right, name
        assert left.group(1) == right.group(1), name


def test_setup_template_loads_as_shipped_and_uncommented() -> None:
    import re

    root = Path(__file__).resolve().parents[2]
    template = (root / "skills/agent-utils-setup/templates/tick-hub/ops.yaml").read_text(
        encoding="utf-8"
    ).replace("{{HARNESS}}", "/tmp/harness")
    assert "/mnt/data" not in template and "mount: /data" in template
    shipped = config_from_yaml(template)
    assert [r.name for r in shipped.reminders] == ["owner_status"]
    # Follow the template's own instruction literally: uncomment every
    # entry under checks:, and nothing else.
    lines = template.splitlines()
    start = lines.index("checks:")
    uncommented = lines[: start + 1] + [
        re.sub(r"^(\s*)# ?", r"\1", line) for line in lines[start + 1 :]
    ]
    loaded = config_from_yaml("\n".join(uncommented) + "\n")
    assert [r.name for r in loaded.reminders] == [
        "owner_status", "btrfs-metadata", "eden-checkouts", "bridge-health",
        "agent-watch", "slot-orphans", "disk-nested-images",
    ]
