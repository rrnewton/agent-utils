from __future__ import annotations

import os
import signal
import subprocess
import sys
from pathlib import Path

from wrkviz.render_temp import render_directory, sweep_stale_renders


def test_stale_render_swept_live_and_foreign_kept(tmp_path: Path) -> None:
    state = tmp_path / ".wrkviz-render"
    dead = subprocess.Popen([sys.executable, "-c", "pass"])
    dead.wait()
    stale = state / f"render-{dead.pid}-old"
    stale.mkdir(parents=True)
    (stale / "render.json").write_bytes(b"x" * 123)
    live = state / f"render-{os.getpid()}-live"
    live.mkdir()
    foreign = state / "keep"
    foreign.mkdir()
    assert sweep_stale_renders(state) == 123
    assert not stale.exists() and live.is_dir() and foreign.is_dir()


def test_sigterm_mid_render_leaves_no_directory(tmp_path: Path) -> None:
    script = (
        "import os,signal,sys\n"
        "from pathlib import Path\n"
        "from wrkviz.render_temp import render_directory\n"
        "with render_directory(Path(sys.argv[1])) as (root, _):\n"
        "    (root / 'big.json').write_bytes(b'x' * 1000)\n"
        "    os.kill(os.getpid(), signal.SIGTERM)\n"
    )
    done = subprocess.run(
        [sys.executable, "-c", script, str(tmp_path)],
        capture_output=True, text=True, check=False,
    )
    assert done.returncode == 128 + signal.SIGTERM, done.stdout + done.stderr
    assert not (tmp_path / ".wrkviz-render").exists()


def test_render_lives_under_output_and_reports_reclaimed(tmp_path: Path) -> None:
    dead = subprocess.Popen([sys.executable, "-c", "pass"])
    dead.wait()
    stale = tmp_path / ".wrkviz-render" / f"render-{dead.pid}-old"
    stale.mkdir(parents=True)
    (stale / "x").write_bytes(b"x" * 7)
    with render_directory(tmp_path) as (root, reclaimed):
        assert root.parent == tmp_path / ".wrkviz-render"
        assert f"render-{os.getpid()}-" in root.name
        assert reclaimed == 7
    assert not (tmp_path / ".wrkviz-render").exists()
