from pathlib import Path
from dagrun.cgroup import Cgroups, _sanitize
def test_malformed_cpu_stat_keeps_the_rest(tmp_path: Path) -> None:
    manager = Cgroups.__new__(Cgroups)
    manager.enabled = True; manager.root = tmp_path; manager._made = {"a"}
    child = tmp_path / _sanitize("a"); child.mkdir()
    (child / "cpu.stat").write_text("usage_usec 100\nbroken\n\nuser_usec 1_000\nsystem_usec 20\n")
    assert manager.cpu_stats("a") == {"usage_usec": 100, "system_usec": 20}
    (child / "cpu.stat").write_bytes(b"usage_usec 100\n\xff\n")
    assert manager.cpu_stats("a") is None
    (child / "cpu.stat").write_text("usage_usec 9223372036854775808\nuser_usec 5\n")
    assert manager.cpu_stats("a") == {"user_usec": 5}
    (child / "cpu.stat").write_text("usage_usec " + "0" * 5000 + "5\n")
    assert manager.cpu_stats("a") == {"usage_usec": 5}
