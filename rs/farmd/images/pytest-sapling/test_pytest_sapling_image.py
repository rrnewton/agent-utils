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
import pathlib
import re
import tempfile
import unittest
from typing import cast

import image_inputs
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
            got = pytest_focused.counts(
                junit, "collecting ... collected 36 items / 2 deselected / 34 selected\n"
            )
            self.assertEqual(
                got,
                {
                    "collected": 36,
                    "junit_tests": 34,
                    "passed": 31,
                    "failed": 1,
                    "errors": 0,
                    "skipped": 2,
                    "deselected": 2,
                },
            )
            code, refusal = pytest_focused.verdict(got, 1)
            self.assertEqual(code, pytest_focused.EXIT_SKIPPED)
            self.assertIn("skipped", refusal or "")
            # The zero refusal keys on JUnit, not collection, since a
            # filter can deselect every case pytest collected.
            zero = dict(got, junit_tests=0, passed=0, failed=0, skipped=0)
            self.assertEqual(
                pytest_focused.verdict(zero, 5)[0], pytest_focused.EXIT_ZERO_JUNIT_TESTS
            )
            red = dict(got, skipped=0)
            self.assertEqual(pytest_focused.verdict(red, 1), (1, None), "a failure keeps its code")
            green = dict(got, failed=0, skipped=0, passed=34)
            self.assertEqual(pytest_focused.verdict(green, 0), (0, None))

    def test_collection_line_is_pytests_own_not_the_suites(self) -> None:
        # Every log shape below is one real pytest writes, minus the
        # captured output a failing case can print after collection.
        cases = [
            # A teardown error adds a JUnit testcase, so JUnit alone
            # can't say how much pytest collected.
            (
                '<testsuite tests="2" failures="1" errors="1" skipped="0"/>',
                "collecting ... collected 1 item\n",
                {"collected": 1, "junit_tests": 2, "deselected": 0},
            ),
            (
                '<testsuite tests="1" failures="1" errors="0" skipped="0"/>',
                "collecting ... collected 1 item\n999 deselected\n"
                "collected 999 items / 999 deselected\n1 failed in 0.01s\n",
                {"collected": 1, "junit_tests": 1, "deselected": 0},
            ),
            (
                '<testsuite tests="0" failures="0" errors="0" skipped="0"/>',
                "collecting ... collected 1 item / 1 deselected / 0 selected\n",
                {"collected": 1, "junit_tests": 0, "deselected": 1},
            ),
            (
                '<testsuite tests="2" failures="0" errors="1" skipped="1"/>',
                "collecting ... collected 1 item / 1 error / 1 skipped\n",
                {"collected": 1, "junit_tests": 2, "deselected": 0},
            ),
            # An ini addopts of -q drops the "collecting ..." prefix.
            (
                '<testsuite tests="1" failures="0" errors="0" skipped="0"/>',
                "collected 2 items / 1 deselected / 1 selected\n",
                {"collected": 2, "junit_tests": 1, "deselected": 1},
            ),
        ]
        with tempfile.TemporaryDirectory() as raw:
            junit = pathlib.Path(raw) / "junit.xml"
            for body, log, want in cases:
                junit.write_text(body)
                got = pytest_focused.counts(junit, log)
                self.assertEqual({key: got[key] for key in want}, want, log)

    def test_a_record_the_runner_cant_read_refuses_by_name(self) -> None:
        log = "collecting ... collected 1 item\n"
        bodies = [
            "",
            '<testsuites><testsuite tests="1"',
            '<testsuite tests="x" failures="0" errors="0" skipped="0"/>',
            '<testsuite tests="-1" failures="0" errors="0" skipped="0"/>',
            '<testsuite tests="1" failures="1" errors="1" skipped="0"/>',
            '<testsuite tests="1"/>',
            "<testsuites/>",
            "<html/>",
        ]
        with tempfile.TemporaryDirectory() as raw:
            root = pathlib.Path(raw)
            junit = root / "junit.xml"
            records = [(body, log) for body in bodies]
            # addopts can suppress the collection line outright, and
            # a record that hides deselection isn't evidence either.
            records.append(
                ('<testsuite tests="1" failures="0" errors="0" skipped="0"/>', "1 passed\n")
            )
            for body, text in records:
                junit.write_text(body)
                code, lines = pytest_focused.judge_record(junit, text, 0)
                self.assertEqual(code, pytest_focused.EXIT_BAD_RECORD, body or text)
                self.assertEqual(len(lines), 1, body or text)
                self.assertIn("REFUSED unevaluated", lines[0])
                self.assertIn("pytest_rc=0", lines[0])
            # An absent file keeps the same name and code, so main()
            # writes result.txt on every path past the run.
            code, lines = pytest_focused.judge_record(root / "absent.xml", log, 2)
            self.assertEqual(code, pytest_focused.EXIT_BAD_RECORD)
            self.assertIn("wrote no JUnit", lines[0])
            # Two records that disagree don't get to keep the greener
            # one: counts land, and then the pair refuses.
            junit.write_text('<testsuite tests="1" failures="1" errors="0" skipped="0"/>')
            code, lines = pytest_focused.judge_record(junit, log, 0)
            self.assertEqual(code, pytest_focused.EXIT_BAD_RECORD)
            self.assertTrue(lines[0].startswith("COUNTS collected=1 junit_tests=1"), lines)
            self.assertIn("disagree", lines[1])
            self.assertEqual(pytest_focused.judge_record(junit, log, 1)[0], 1)

    def test_machine_identity_and_declared_environment(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            root = pathlib.Path(raw)
            self.assertIsNotNone(pytest_focused.machine_id_refusal(root / "absent"))
            (root / "empty").write_text("")
            refusal = pytest_focused.machine_id_refusal(root / "empty") or ""
            self.assertIn("host_machine_id", refusal)
            identity = "0123456789abcdef0123456789abcdef"
            for name, body in (("id", identity + "\n"), ("bare", identity)):
                (root / name).write_text(body)
                self.assertIsNone(pytest_focused.machine_id_refusal(root / name), name)
            # Non-empty isn't an identity. The runner mirrors farmd's
            # probe, so a shared placeholder baked into a future image
            # refuses at 82 instead of naming every worker the same
            # host, and no refusal carries what it read.
            for name, body in (
                ("placeholder", "synthetic-shared-id\n"),
                ("blank", "  \n"),
                ("short", "abc\n"),
                ("upper", identity.upper() + "\n"),
                ("junk", identity + " extra\n"),
                ("two", identity + "\n" + identity + "\n"),
                ("crlf", identity + "\r\n"),
                ("long", "a" * 200),
            ):
                (root / name).write_text(body)
                refusal = pytest_focused.machine_id_refusal(root / name) or ""
                self.assertIn("32 lowercase hex", refusal, name)
                self.assertIn("host_machine_id", refusal, name)
                self.assertNotIn(identity, refusal, name)
                self.assertNotIn("synthetic-shared-id", refusal, name)
            self.assertIn(
                "at least 65 bytes",
                pytest_focused.machine_id_refusal(root / "long") or "",
            )
        env = pytest_focused.environment(pathlib.Path("/work"))
        self.assertEqual(env["SL_REPO_IDENTITY"], "hg")
        self.assertEqual(env["TESTTMP"], "/work/testtmp")
        self.assertTrue(env["PATH"].startswith("/opt/pytest-sapling/sapling:"))
        self.assertEqual(env["PYTHONDONTWRITEBYTECODE"], "1")
        # The runner never prints an identity it read.
        source = (HERE / "pytest_focused.py").read_text()
        self.assertNotIn("read_text().strip()\n    lines", source)
        self.assertIsNone(re.search(r"machine_id=.*\{value", source))


if __name__ == "__main__":
    unittest.main(verbosity=2)
