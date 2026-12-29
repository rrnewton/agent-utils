"""Exercise the manifest boundary without provisioning or retiring a resource."""

import json
import unittest
from pathlib import PurePosixPath

from wrkslots.finish_manifest import (
    BranchOutput,
    Credential,
    FinishManifestError,
    PathOutput,
    Resource,
    parse_finish_manifest,
)


def declaration():
    return {
        "schema": "wrkslots-finish/v1",
        "task": "task-12",
        "owner": "worker-2",
        "resource": {"kind": "server", "authority": "provider-a", "id": "615", "generation": 3},
        "roots": ["/work/task-12", "/scratch/task-12"],
        "outputs": [
            {
                "kind": "branch",
                "source": "/work/task-12/repo",
                "ref": "refs/heads/fix/input",
                "remote": "project-origin",
                "destination_ref": "refs/heads/fix/input",
            },
            {"kind": "file", "source": "/scratch/task-12/result.json",
             "destination": "/exports/task-12/result.json"},
        ],
        "credentials": [{"authority": "farm", "id": "worker-2"}],
    }


class FinishManifestTests(unittest.TestCase):
    def test_preserves_immutable_identity_and_typed_outputs(self):
        manifest = parse_finish_manifest(json.dumps(declaration()))
        self.assertEqual(manifest.resource, Resource("server", "provider-a", "615", 3))
        self.assertEqual(manifest.credentials, (Credential("farm", "worker-2"),))
        self.assertIsInstance(manifest.outputs[0], BranchOutput)
        self.assertEqual(manifest.outputs[1], PathOutput(
            "file", PurePosixPath("/scratch/task-12/result.json"),
            PurePosixPath("/exports/task-12/result.json"),
        ))

    def test_digest_binds_outputs_and_generation(self):
        data = declaration()
        first = parse_finish_manifest(json.dumps(data))
        self.assertEqual(first.digest, parse_finish_manifest(
            json.dumps(data, sort_keys=True, indent=2)
        ).digest)
        data["outputs"][1]["destination"] = "/exports/task-12/other.json"
        second = parse_finish_manifest(json.dumps(data))
        self.assertNotEqual(first.digest, second.digest)
        data["resource"]["generation"] = 4
        self.assertNotEqual(second.digest, parse_finish_manifest(json.dumps(data)).digest)

    def test_refuses_nested_duplicate_key(self):
        duplicate = json.dumps(declaration()).replace('"id": "615"', '"id": "615", "id": "616"')
        with self.assertRaisesRegex(FinishManifestError, "invalid finish manifest JSON"):
            parse_finish_manifest(duplicate)

    def test_refuses_unrelated_or_ambiguous_source_paths(self):
        for source in ("/scratch/task-123/result.json", "/scratch/task-12/../result.json", "result.json"):
            with self.subTest(source=source):
                data = declaration()
                data["outputs"][1]["source"] = source
                with self.assertRaises(FinishManifestError):
                    parse_finish_manifest(json.dumps(data))

    def test_refuses_overlapping_destination_or_duplicate_target(self):
        for destination in ("/scratch/task-12/result.json", "/scratch"):
            with self.subTest(destination=destination):
                data = declaration()
                data["outputs"][1]["destination"] = destination
                with self.assertRaisesRegex(FinishManifestError, "disjoint"):
                    parse_finish_manifest(json.dumps(data))
        data = declaration()
        data["outputs"].append(data["outputs"][1])
        with self.assertRaisesRegex(FinishManifestError, "distinct destination"):
            parse_finish_manifest(json.dumps(data))

    def test_refuses_invalid_branch_ref(self):
        data = declaration()
        data["outputs"][0]["destination_ref"] = "refs/heads/../main"
        with self.assertRaisesRegex(FinishManifestError, "full branch ref"):
            parse_finish_manifest(json.dumps(data))

    def test_refuses_boolean_generation_and_credential_values(self):
        data = declaration()
        data["resource"]["generation"] = True
        with self.assertRaisesRegex(FinishManifestError, "positive integer"):
            parse_finish_manifest(json.dumps(data))
        data = declaration()
        data["credentials"][0]["secret"] = "should-not-be-part-of-a-manifest"
        with self.assertRaisesRegex(FinishManifestError, "requires exactly"):
            parse_finish_manifest(json.dumps(data))
