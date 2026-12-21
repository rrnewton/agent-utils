#!/usr/bin/env python3
"""The pytest/Sapling recipe's own tests (#3188), offline and light.

These judge the pins, the runner's refusals, and the terms against
each other. They build no image and fetch nothing, because a 6 GB
base and 40 MB of inputs aren't a validation step; the disposable
job on a real box is that proof, and the README records it.
"""

from __future__ import annotations

import hashlib
import json
import os
import pathlib
import re
import sys
import tempfile
import unittest
from typing import cast

import image_inputs
import install_inputs
import pytest_focused

HERE = pathlib.Path(__file__).resolve().parent


class ManifestTest(unittest.TestCase):
    def test_pins_are_the_proven_closure(self) -> None:
        manifest = image_inputs.load(HERE / "inputs.json")
        self.assertEqual(
            {i.name: i.version for i in manifest.inputs},
            {
                "pytest": "9.2.0",
                "iniconfig": "2.3.1",
                "packaging": "26.4",
                "pluggy": "1.7.0",
                "pygments": "2.21.0",
                "sapling": "0.2.20261103-145137+6282ac56",
                "pip": "26.3.1",
            },
        )
        # Git is the base's, so no input may smuggle a second one in.
        self.assertEqual(manifest.base_git, "2.43.0")
        self.assertNotIn("git", [i.name for i in manifest.inputs])
        self.assertTrue(manifest.base_image.startswith("localhost/rust-cargo-focused-v6@sha256:"))

    def test_containerfile_and_terms_name_the_same_pins(self) -> None:
        manifest = image_inputs.load(HERE / "inputs.json")
        containerfile = (HERE / "Containerfile").read_text()
        self.assertIn(f"ARG BASE={manifest.base_image}", containerfile)
        for forbidden in ("curl ", "wget ", "apt-get", "dnf ", "pip install http"):
            self.assertNotIn(forbidden, containerfile)
        self.assertIn("--network=none", (HERE / "build_image.py").read_text())
        self.assertIn("--pull=never", (HERE / "build_image.py").read_text())
        self.assertIn("--no-index", (HERE / "install_inputs.py").read_text())
        terms = (HERE / "README.md").read_text()
        for item in manifest.inputs:
            self.assertIn(item.sha256, terms, f"{item.name} hash isn't in the terms")
            self.assertIn(item.version, terms, f"{item.name} version isn't in the terms")
        self.assertIn(manifest.base_image, terms)
        # Dark, and said so: no standing profile may be read out of
        # the terms as already agreed.
        self.assertIn("Dark", terms)
        self.assertIn('"host_machine_id": true', terms)
        baked = re.findall(r"localhost/pytest-sapling-v1@sha256:[0-9a-f]{64}", terms)
        self.assertTrue(baked and len(set(baked)) == 1, "the terms don't name one baked digest")
        self.assertNotIn("PENDING", terms)
        # The terms claim only the boundaries the code actually holds:
        # JUnit rows aren't collection, a checkout's conftest and ini
        # are trusted job code, and an expected failure isn't coverage.
        self.assertIn("test ! -L /etc/machine-id", containerfile)
        self.assertIn("junit_tests=31", terms)
        self.assertNotIn("collected=31", terms)
        self.assertNotIn("can't add a plugin", terms)
        for want in ("conftest.py", "addopts", "xfailed", "manifest-host-machine-id-unmodelled"):
            self.assertIn(want, terms)

    def test_verify_refuses_wrong_extra_and_missing_bytes(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = pathlib.Path(raw)
            payload = b"pinned bytes"
            doc = cast(
                "dict[str, object]", json.loads((HERE / "inputs.json").read_text())
            )
            rows = cast("list[dict[str, object]]", doc["inputs"])
            for row in rows:
                row["size"] = len(payload)
                row["sha256"] = hashlib.sha256(payload).hexdigest()
            (root / "inputs.json").write_text(json.dumps(doc))
            manifest = image_inputs.load(root / "inputs.json")
            inputs = root / "inputs"
            inputs.mkdir()
            for item in manifest.inputs:
                (inputs / item.filename).write_bytes(payload)
            self.assertEqual(len(image_inputs.verify(manifest, inputs)), len(rows))
            (inputs / manifest.inputs[0].filename).write_bytes(b"other bytes!")
            with self.assertRaises(SystemExit) as caught:
                image_inputs.verify(manifest, inputs)
            self.assertIn("refusing bytes", str(caught.exception))
            (inputs / manifest.inputs[0].filename).write_bytes(payload)
            (inputs / "sneaky-1.0-py3-none-any.whl").write_bytes(payload)
            with self.assertRaises(SystemExit):
                image_inputs.verify(manifest, inputs)
            (inputs / "sneaky-1.0-py3-none-any.whl").unlink()
            (inputs / manifest.inputs[1].filename).unlink()
            with self.assertRaises(SystemExit):
                image_inputs.verify(manifest, inputs)
            with self.assertRaises(SystemExit) as caught:
                image_inputs.verify(manifest, root / "absent")
            self.assertIn("sanctioned route", str(caught.exception))

    def test_manifest_refuses_unpinned_shapes(self) -> None:
        base = cast("dict[str, object]", json.loads((HERE / "inputs.json").read_text()))
        cases: list[dict[str, object]] = []
        tagged = json.loads(json.dumps(base))
        tagged["base"]["image"] = "localhost/rust-cargo-focused-v6:latest"
        cases.append(tagged)
        extra = json.loads(json.dumps(base))
        extra["registry"] = "somewhere"
        cases.append(extra)
        unhashed = json.loads(json.dumps(base))
        unhashed["inputs"][0]["sha256"] = "latest"
        cases.append(unhashed)
        escaping = json.loads(json.dumps(base))
        escaping["inputs"][0]["filename"] = "../pytest.whl"
        cases.append(escaping)
        # Strict means every block: an unread base field is a pin
        # nobody enforces, and a missing descriptive field counts too.
        base_extra = json.loads(json.dumps(base))
        base_extra["base"]["registry"] = "somewhere"
        cases.append(base_extra)
        git_extra = json.loads(json.dumps(base))
        git_extra["base"]["git"]["url"] = "https://x"
        cases.append(git_extra)
        no_os = json.loads(json.dumps(base))
        del no_os["base"]["os"]
        cases.append(no_os)
        no_note = json.loads(json.dumps(base))
        del no_note["base"]["git"]["note"]
        cases.append(no_note)
        bad_os = json.loads(json.dumps(base))
        bad_os["base"]["os"] = 24
        cases.append(bad_os)
        bad_package = json.loads(json.dumps(base))
        bad_package["base"]["git"]["package"] = ""
        cases.append(bad_package)
        with tempfile.TemporaryDirectory() as raw:
            for n, doc in enumerate(cases):
                path = pathlib.Path(raw) / f"{n}.json"
                path.write_text(json.dumps(doc))
                with self.assertRaises(SystemExit, msg=f"case {n} loaded"):
                    image_inputs.load(path)


class RunnerTest(unittest.TestCase):
    def test_argv_is_targets_and_one_filter(self) -> None:
        self.assertEqual(
            pytest_focused.parse_argv(["py/x/test_a.py::test_one", "py/x/test_b.py"]),
            (None, ["py/x/test_a.py::test_one", "py/x/test_b.py"]),
        )
        self.assertEqual(
            pytest_focused.parse_argv(["-k", "salvage and not slow", "py/x"]),
            ("salvage and not slow", ["py/x"]),
        )
        for argv in (
            [],
            ["-k"],
            ["-k", "x"],
            ["--collect-only", "py/x"],
            ["py/x", "-p", "evil"],
            ["-p", "evil", "py/x"],
            ["/etc"],
            ["../outside.py"],
            ["py/../../etc/passwd"],
            [""],
        ):
            with self.assertRaises(ValueError, msg=f"{argv} ran"):
                pytest_focused.parse_argv(argv)

    def test_targets_leave_the_checkout_as_a_directory(self) -> None:
        # Sapling sniffs the repository it stands in, so the suite
        # runs from /work and targets arrive absolute.
        self.assertEqual(
            pytest_focused.checkout_target("py/x/test_a.py::test_one"),
            "/checkout/py/x/test_a.py::test_one",
        )
        self.assertEqual(pytest_focused.checkout_target("py/x"), "/checkout/py/x")
        self.assertIn("cwd=WORK", (HERE / "pytest_focused.py").read_text())

    def test_counts_and_refusals(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            junit = pathlib.Path(raw) / "junit.xml"
            junit.write_text(
                '<testsuites><testsuite tests="34" failures="1" errors="0" skipped="2"/>'
                "</testsuites>"
            )
            # JUnit's tests isn't collection (36 here), and only the
            # first, anchored collection line may name deselection:
            # captured test output later in the log isn't evidence.
            got = pytest_focused.counts(
                junit,
                "collecting ... collected 36 items / 2 deselected / 34 selected\n"
                "collecting ... collected 999 items / 999 deselected / 0 selected\n",
            )
            self.assertEqual(
                got,
                {
                    "junit_tests": 34,
                    "passed": 31,
                    "failed": 1,
                    "errors": 0,
                    "skipped": 2,
                    "deselected": 2,
                },
            )
            junit.write_text('<testsuite tests="1" failures="1" errors="0" skipped="0"/>')
            spoofed = pytest_focused.counts(
                junit,
                "collecting ... collected 1 item\n"
                "999 deselected\n"
                "collecting ... collected 999 items / 999 deselected / 0 selected\n",
            )
            self.assertEqual(spoofed["deselected"], 0)
            # A failure beside its teardown error is two JUnit rows for
            # one collected test, which is exactly why the label says so.
            junit.write_text('<testsuite tests="2" failures="1" errors="1" skipped="0"/>')
            teardown = pytest_focused.counts(junit, "collecting ... collected 1 item\n")
            self.assertEqual((teardown["junit_tests"], teardown["passed"]), (2, 0))
            code, refusal = pytest_focused.verdict(got, 1)
            self.assertEqual(code, pytest_focused.EXIT_SKIPPED)
            self.assertIn("skipped", refusal or "")
            zero = dict(got, junit_tests=0, passed=0, failed=0, skipped=0)
            self.assertEqual(pytest_focused.verdict(zero, 5)[0], pytest_focused.EXIT_ZERO_COLLECTED)
            red = dict(got, skipped=0)
            self.assertEqual(pytest_focused.verdict(red, 1), (1, None), "a failure keeps its code")
            green = dict(got, failed=0, skipped=0, passed=34)
            self.assertEqual(pytest_focused.verdict(green, 0), (0, None))
            # A collection error collects nothing but leaves one JUnit
            # error row; the zero refusal keys on JUnit, so pytest's
            # own red code survives instead of becoming unevaluated.
            collerr = dict(got, junit_tests=1, passed=0, failed=0, errors=1, skipped=0)
            self.assertEqual(pytest_focused.verdict(collerr, 2), (2, None))
            # The greener record never wins a disagreement.
            for bad in (red, dict(green, errors=1, passed=33)):
                code, refusal = pytest_focused.verdict(bad, 0)
                self.assertEqual(code, pytest_focused.EXIT_NO_JUNIT, bad)
                self.assertIn("disagrees", refusal or "")

    def test_corrupt_junit_refuses_by_name(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = pathlib.Path(raw)
            log = root / "pytest.log"
            log.write_text("collecting ... collected 1 item\n")
            junit = root / "junit.xml"
            code, lines = pytest_focused.run_evidence(junit, log, 1)
            self.assertEqual(code, pytest_focused.EXIT_NO_JUNIT)
            self.assertIn("no JUnit", lines[0])
            for body in (
                "",
                '<testsuites><testsuite tests="1"',
                '<testsuite tests="x" failures="0" errors="0" skipped="0"/>',
                '<testsuite tests="-1" failures="0" errors="0" skipped="0"/>',
                '<testsuite tests="1" failures="1" errors="1" skipped="0"/>',
                '<testsuite tests="1"/>',
                "<testsuites/>",
                '<notjunit tests="1" failures="0" errors="0" skipped="0"/>',
            ):
                junit.write_text(body)
                code, lines = pytest_focused.run_evidence(junit, log, 1)
                self.assertEqual(code, pytest_focused.EXIT_NO_JUNIT, body)
                self.assertIn("unreadable JUnit", lines[0], body)
                self.assertIn("pytest exited 1", lines[0], body)
                self.assertFalse(any(x.startswith("COUNTS") for x in lines), body)
            junit.write_text('<testsuite tests="1" failures="0" errors="0" skipped="0"/>')
            code, lines = pytest_focused.run_evidence(junit, log, 0)
            self.assertEqual(code, 0)
            self.assertEqual(
                lines,
                ["COUNTS junit_tests=1 passed=1 failed=0 errors=0 skipped=0 "
                 "deselected=0 pytest_rc=0"],
            )

    def test_machine_identity_and_declared_environment(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = pathlib.Path(raw)
            self.assertIsNotNone(pytest_focused.machine_id_refusal(root / "absent"))
            (root / "empty").write_text("")
            refusal = pytest_focused.machine_id_refusal(root / "empty") or ""
            self.assertIn("host_machine_id", refusal)
            (root / "id").write_text("0123456789abcdef0123456789abcdef\n")
            self.assertIsNone(pytest_focused.machine_id_refusal(root / "id"))
            (root / "bare").write_text("0123456789abcdef0123456789abcdef")
            self.assertIsNone(pytest_focused.machine_id_refusal(root / "bare"))
            # farmd's shape, mirrored: a baked shared name refuses
            # instead of running under it, and no refusal carries it.
            for n, body in enumerate(
                (
                    "synthetic-shared-id\n",
                    "0123456789ABCDEF0123456789ABCDEF\n",
                    "0123456789abcdef0123456789abcdef\r\n",
                    "0123456789abcdef0123456789abcdef\n\n",
                    "  \n",
                    "0123456789abcdef0123456789abcde\n",
                )
            ):
                path = root / f"bad{n}"
                path.write_text(body)
                refusal = pytest_focused.machine_id_refusal(path) or ""
                self.assertIn("32 lowercase hex", refusal, body)
                if body.strip():
                    self.assertNotIn(body.strip(), refusal)
        env = pytest_focused.environment(pathlib.Path("/work"))
        self.assertEqual(env["SL_REPO_IDENTITY"], "hg")
        self.assertEqual(env["TESTTMP"], "/work/testtmp")
        self.assertTrue(env["PATH"].startswith("/opt/pytest-sapling/sapling:"))
        self.assertEqual(env["PYTHONDONTWRITEBYTECODE"], "1")
        # The runner never prints an identity it read.
        source = (HERE / "pytest_focused.py").read_text()
        self.assertNotIn("read_text().strip()\n    lines", source)
        self.assertIsNone(re.search(r"machine_id=.*\{value", source))

    def test_broken_toolchain_and_symlinked_mountpoint_refuse(self) -> None:
        env = dict(os.environ)
        self.assertEqual(
            pytest_focused.version_line([sys.executable, "-c", "print('sl 1.0')"], env),
            "sl 1.0",
        )
        for program in ("raise SystemExit(3)", "pass"):
            with self.assertRaises(ValueError):
                pytest_focused.version_line([sys.executable, "-c", program], env)
        with tempfile.TemporaryDirectory() as raw:
            root = pathlib.Path(raw)
            (root / "real").write_text("")
            self.assertIsNone(install_inputs.mountpoint_refusal(root / "real"))
            (root / "link").symlink_to(root / "real")
            self.assertIn("real file", install_inputs.mountpoint_refusal(root / "link") or "")
            self.assertIsNotNone(install_inputs.mountpoint_refusal(root / "absent"))
            self.assertIsNotNone(install_inputs.mountpoint_refusal(root))


if __name__ == "__main__":
    unittest.main(verbosity=2)
