#!/usr/bin/env python3
"""Bake the pytest/Sapling image into a store an operator names (#3188).

    build_image.py --storage-root DIR [--inputs DIR] [--tag NAME]

The script fetches nothing and pulls nothing. Inputs arrive through
whatever route the operator's network policy sanctions, the base has
to be in the store already, and the build itself runs at
`--network=none` with `--pull=never`, so a missing base is a refusal
rather than a registry visit nobody agreed to. It prints the digest
that store actually holds afterwards, because a digest copied from
another box or an archive route doesn't count.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
from typing import cast

import image_inputs

DEFAULT_TAG = "localhost/pytest-sapling-v1"
RECIPE = ("inputs.json", "image_inputs.py", "install_inputs.py", "pytest_focused.py", "Containerfile")


def run(argv: list[str], quiet: bool = False) -> str:
    print("+", " ".join(argv), flush=True)
    done = subprocess.run(argv, capture_output=True, text=True, check=False)
    if not quiet:
        sys.stdout.write(done.stdout)
    sys.stderr.write(done.stderr)
    if done.returncode != 0:
        raise SystemExit(f"build: {argv[0]} exited {done.returncode}")
    return done.stdout


def main(argv: list[str]) -> int:
    here = pathlib.Path(__file__).resolve().parent
    parser = argparse.ArgumentParser(description="Bake the pinned pytest/Sapling farm image")
    parser.add_argument(
        "--storage-root",
        required=True,
        help="Podman storage root holding root/ and run/; name a disposable one",
    )
    parser.add_argument("--inputs", default=str(here / "inputs"), help="the fetched inputs")
    parser.add_argument("--tag", default=DEFAULT_TAG)
    parser.add_argument("--podman", default="podman")
    args = parser.parse_args(argv[1:])

    manifest = image_inputs.load(here / "inputs.json")
    inputs = pathlib.Path(args.inputs).resolve()
    for line in image_inputs.verify(manifest, inputs):
        print(line)
    store = pathlib.Path(args.storage_root).resolve()
    podman = [args.podman, "--root", str(store / "root"), "--runroot", str(store / "run")]
    # The base, judged before the build: --pull=never would refuse it
    # anyway, but late and in Podman's words rather than the recipe's.
    inspect = subprocess.run(
        podman + ["image", "inspect", manifest.base_image],
        capture_output=True,
        text=True,
        check=False,
    )
    if inspect.returncode != 0:
        raise SystemExit(
            f"build: the pinned base {manifest.base_image} isn't in {store}, "
            "and this recipe pulls nothing; seed that store first"
        )

    with tempfile.TemporaryDirectory(prefix="pytest-sapling-context-") as raw:
        context = pathlib.Path(raw)
        for name in RECIPE:
            shutil.copyfile(here / name, context / name)
        shutil.copytree(inputs, context / "inputs")
        run(
            podman
            + [
                "build",
                "--network=none",
                "--pull=never",
                "--build-arg",
                f"BASE={manifest.base_image}",
                "-t",
                args.tag,
                "-f",
                str(context / "Containerfile"),
                str(context),
            ]
        )
    out = run(podman + ["image", "inspect", args.tag], quiet=True)
    records = cast("list[dict[str, object]]", json.loads(out))
    record = records[0]
    print(
        json.dumps(
            {
                "image": f"{args.tag}@{record.get('Digest')}",
                "digest": record.get("Digest"),
                "id": record.get("Id"),
                "size": record.get("Size"),
                "base": manifest.base_image,
                "storage_root": str(store),
            },
            indent=1,
        )
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
