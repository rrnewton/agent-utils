from wrkslots import sandbox


def test_unmounted_cache_root_earns_no_trust(tmp_path, monkeypatch):
    (tmp_path / ".wrkslots.yml").write_text("build_cache_root: /mnt/not-an-image\n")
    assert sandbox._proven_build_cache({"project_root": str(tmp_path)}) is None


def test_spoofed_mnt_directory_earns_no_trust(tmp_path):
    cache = tmp_path / "mnt" / "build-out"; cache.mkdir(parents=True)
    (tmp_path / ".wrkslots.yml").write_text(f"build_cache_root: {cache}\n")
    # A plain directory, however it's named, isn't a loop mount.
    assert sandbox._proven_build_cache({"project_root": str(tmp_path)}) is None


def test_missing_config_earns_no_trust(tmp_path):
    assert sandbox._proven_build_cache({"project_root": str(tmp_path)}) is None
