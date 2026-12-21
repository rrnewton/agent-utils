#!/usr/bin/env python3
"""Install the pinned inputs inside the image build (#3188).

The build runs at `--network=none`, and this step wouldn't use a
network if it had one: the manifest's bytes are already in the
context, pip resolves pytest's closure from them alone with
`--no-index`, and Sapling is its publisher's release tree unpacked
as it shipped. Verifying the hashes again in here isn't ceremony,
either. The host checked what it staged, while this checks what the
build actually received, and those are only the same claim where
nothing went wrong in between.
"""

from __future__ import annotations

import importlib.metadata
import os
import pathlib
import platform
import shutil
import subprocess
import sys
import tarfile

import image_inputs

PREFIX = pathlib.Path("/opt/pytest-sapling")


def run(argv: list[str], env: dict[str, str] | None = None) -> str:
    print("+", " ".join(argv), flush=True)
    done = subprocess.run(argv, capture_output=True, text=True, env=env, check=False)
    sys.stdout.write(done.stdout)
    sys.stderr.write(done.stderr)
    if done.returncode != 0:
        raise SystemExit(f"install: {argv[0]} exited {done.returncode}")
    return done.stdout


def mountpoint_refusal(path: pathlib.Path) -> str | None:
    """Whether the base owes a real identity file to mount over.

    A symlink won't do, however good its target looks: farmd's probe
    and the terms both insist on a real file, and a future base bump
    that links the path elsewhere should fail the bake rather than
    the first job.
    """
    if path.is_symlink() or not path.is_file():
        return (
            f"install: the base has no {path} real file to mount over "
            "(absent, a directory, or a symlink), and a read-only root "
            "won't grow one at job time"
        )
    return None


def main(argv: list[str]) -> int:
    stage = pathlib.Path(argv[1]) if len(argv) > 1 else pathlib.Path("/build")
    manifest = image_inputs.load(stage / "inputs.json")
    for line in image_inputs.verify(manifest, stage / "inputs"):
        print(line)

    # The base is pinned by digest, so these shouldn't be able to
    # move. They're asserted anyway, because the recipe takes the
    # base as a build argument and a wrong one should fail here,
    # naming the toolchain, rather than at a job three weeks later.
    if platform.python_version() != manifest.base_python:
        raise SystemExit(
            f"install: python {platform.python_version()}, want the base's "
            f"{manifest.base_python} (the wheels and Sapling were proven on it)"
        )
    git = shutil.which("git")
    if git is None:
        raise SystemExit("install: the base carries no git, and this recipe fetches none")
    version = subprocess.run([git, "--version"], capture_output=True, text=True, check=True)
    if version.stdout.strip() != f"git version {manifest.base_git}":
        raise SystemExit(
            f"install: {version.stdout.strip()!r}, want the base's git {manifest.base_git}"
        )
    refusal = mountpoint_refusal(pathlib.Path("/etc/machine-id"))
    if refusal is not None:
        raise SystemExit(refusal)

    inputs = stage / "inputs"
    site = PREFIX / "site"
    site.mkdir(parents=True)
    # The base has no pip and it's externally managed, so pip runs
    # straight out of its own pinned wheel and installs into a target
    # directory. It doesn't ride into the image: a test image that can
    # install packages at job time is a wider thing than one that
    # can't, even at network none.
    pip_wheel = inputs / manifest.one("pip").filename
    env = dict(os.environ, PYTHONPATH=str(pip_wheel), PIP_NO_CACHE_DIR="1", HOME="/tmp")
    pytest = manifest.one("pytest")
    run(
        [
            sys.executable,
            "-m",
            "pip",
            "install",
            "--no-index",
            "--find-links",
            str(inputs),
            "--target",
            str(site),
            "--no-compile",
            f"pytest=={pytest.version}",
        ],
        env=env,
    )
    # What pip resolved, judged against the manifest rather than
    # trusted: --no-deps would have hidden a closure that grew, and
    # a version the manifest doesn't name must not reach the image.
    sys.path.insert(0, str(site))
    for item in manifest.inputs:
        if item.role != "runtime" or item.name == "sapling":
            continue
        got = importlib.metadata.version(item.name)
        if got != item.version:
            raise SystemExit(f"install: {item.name} {got}, want {item.version}")
        print(f"installed {item.name} {got}")
    distributions = sorted(d.metadata["Name"].lower() for d in importlib.metadata.distributions(path=[str(site)]))
    want = sorted(
        i.name for i in manifest.inputs if i.role == "runtime" and i.name != "sapling"
    )
    if distributions != want:
        raise SystemExit(f"install: site holds {distributions}, want exactly {want}")

    sapling = manifest.one("sapling")
    target = PREFIX / "sapling"
    target.mkdir()
    with tarfile.open(inputs / sapling.filename, "r:xz") as tar:
        # The data filter refuses absolute paths, links out of the
        # tree, and device nodes, which a release tarball has no
        # business carrying however good its hash is.
        tar.extractall(target, filter="data")
    sl = target / "sl"
    if not os.access(sl, os.X_OK):
        raise SystemExit("install: the Sapling release carries no executable sl")
    out = run([str(sl), "--version"], env=dict(os.environ, HOME="/tmp"))
    if sapling.version not in out:
        raise SystemExit(f"install: sl says {out.strip()!r}, want {sapling.version}")

    # The manifest rides into the image, so a job's result can name
    # the hash of the pins it ran under without anyone looking the
    # recipe up afterwards.
    shutil.copyfile(stage / "inputs.json", PREFIX / "inputs.json")
    print(f"installed under {PREFIX}: site, sapling, inputs.json")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
