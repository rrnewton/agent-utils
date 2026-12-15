import json, subprocess, sys
from pathlib import Path
ROOT = Path(__file__).resolve().parents[2]
def test_smoke_sum_words(tmp_path: Path) -> None:
    fake = tmp_path / "muse"
    fake.write_text("#!/bin/sh\ncase \"$*\" in *list*) echo live;; *dead*) echo nope; exit 1;; *) echo 42;; esac\n")
    fake.chmod(0o755)
    done = subprocess.run([sys.executable, str(ROOT/"scripts/model_smoke.py"),
        "--binary", str(fake), "live", "dead"], capture_output=True, text=True)
    rows = json.loads(done.stdout)
    assert [r["ok"] for r in rows] == [True, False]
    assert rows[0]["words_in"] > 0 and rows[0]["words_out"] == 1
