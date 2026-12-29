"""Read-only slot inspection against Git and simulated host inventory."""

from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from wrkslots import cli, finish_dry_run


def git(path, *args):
    return subprocess.check_output(
        ["git", "-C", str(path), "-c", "user.name=Test", "-c", "user.email=test@example.com", *args],
        text=True, stderr=subprocess.DEVNULL,
    ).strip()


class FinishDryRunTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.base = Path(directory.name)
        self.slot = self.base / "slot"
        self.slot.mkdir()
        git(self.slot, "init", "-b", "main")

    def test_reports_results_in_target_and_symlink_out_without_reading_target(self):
        (self.slot / ".gitignore").write_text("target/\n")
        (self.slot / "tracked").write_text("original\n")
        git(self.slot, "add", ".")
        git(self.slot, "commit", "-m", "initial")
        (self.slot / "tracked").write_text("changed\n")
        results = self.slot / "target" / "results"
        results.mkdir(parents=True)
        (results / "summary.json").write_text("{}\n")
        outside = self.base / "outside"
        outside.write_text("outside scope")
        (self.slot / "target" / "outside-link").symlink_to(outside)
        deps = self.slot / "target" / "debug" / "deps"
        deps.mkdir(parents=True)
        (deps / "cli-0123456789abcdef.d").touch()
        index = self.slot / ".git" / "index"
        original_index = (index.read_bytes(), index.stat().st_mtime_ns)

        with patch.object(cli, "_is_cargo_target_dir", return_value=True):
            findings = finish_dry_run._checkout_files(cli._GitVcs(), self.slot, self.slot)

        self.assertIn(("ignored file", str(results / "summary.json")), findings)
        self.assertIn(("symlink leaves slot", str(self.slot / "target" / "outside-link")), findings)
        self.assertTrue(any(kind == "changed file" and "tracked" in line for kind, line in findings))
        self.assertFalse(any("cli-0123456789abcdef.d" in line for _, line in findings))
        self.assertEqual((index.read_bytes(), index.stat().st_mtime_ns), original_index)
        self.assertEqual(outside.read_text(), "outside scope")

    def test_fresh_remote_refs_override_deleted_tracking_ref(self):
        remote = self.base / "remote.git"
        remote.mkdir()
        git(remote, "init", "--bare")
        (self.slot / "source").write_text("base\n")
        git(self.slot, "add", ".")
        git(self.slot, "commit", "-m", "base")
        git(self.slot, "remote", "add", "origin", str(remote))
        git(self.slot, "push", "origin", "main")
        start = git(self.slot, "rev-parse", "HEAD")
        (self.slot / "source").write_text("updated\n")
        git(self.slot, "commit", "-am", "new work")
        head = git(self.slot, "rev-parse", "HEAD")
        vcs = cli._GitVcs()
        authority = vcs.remote_authority(self.slot, "origin")
        checkout = cli.Checkout(
            "checkout", str(self.slot), str(self.slot), "main", start,
            "origin", authority.sha256, "refs/remotes/origin/main", head,
        )
        git(self.slot, "push", "origin", "HEAD:refs/heads/published")
        self.assertEqual(finish_dry_run._unpublished(vcs, checkout, self.slot, self.slot, private_common=True), [])
        git(remote, "update-ref", "-d", "refs/heads/published")
        before = git(self.slot, "show-ref")
        self.assertIn("refs/remotes/origin/published", before)
        self.assertEqual(finish_dry_run._unpublished(vcs, checkout, self.slot, self.slot, private_common=True),
                         [("unpublished commit", f"{self.slot}: {head}")])
        self.assertEqual(git(self.slot, "show-ref"), before)

    def test_private_store_includes_side_ref_and_detached_worktree(self):
        remote = self.base / "remote.git"
        remote.mkdir()
        git(remote, "init", "--bare")
        (self.slot / "source").write_text("base\n")
        git(self.slot, "add", ".")
        git(self.slot, "commit", "-m", "base")
        git(self.slot, "remote", "add", "origin", str(remote))
        git(self.slot, "push", "origin", "main")
        start = git(self.slot, "rev-parse", "HEAD")
        git(self.slot, "switch", "-c", "backup")
        (self.slot / "source").write_text("side branch\n")
        git(self.slot, "commit", "-am", "side")
        side = git(self.slot, "rev-parse", "HEAD")
        git(self.slot, "switch", "main")
        nested = self.slot / "detached"
        git(self.slot, "worktree", "add", "--detach", str(nested), start)
        (nested / "source").write_text("detached worktree\n")
        git(nested, "commit", "-am", "detached")
        detached = git(nested, "rev-parse", "HEAD")
        vcs = cli._GitVcs()
        authority = vcs.remote_authority(self.slot, "origin")
        checkout = cli.Checkout(
            "checkout", str(self.slot), str(self.slot), "main", start,
            "origin", authority.sha256, "refs/remotes/origin/main", start,
        )
        self.assertCountEqual(
            finish_dry_run._unpublished(vcs, checkout, self.slot, self.slot, private_common=True),
            [("unpublished commit", f"{self.slot}: {commit}") for commit in (side, detached)],
        )
        self.assertEqual(
            finish_dry_run._unpublished(vcs, checkout, self.slot, self.slot, private_common=False), [],
        )

    def test_empty_podman_view_does_not_clear_unknown_store_coverage(self):
        record = SimpleNamespace(slot="slot", checkouts=())
        with (
            patch.object(cli, "_record_slot_directory", return_value=self.slot),
            patch.object(cli, "_read_self_mount_entries", return_value=()),
            patch.object(cli, "_capture_process_path_census", return_value=SimpleNamespace(matches=())),
            patch.object(finish_dry_run, "_container_holders", return_value=[]),
            patch.object(cli, "_assert_record_paths"),
            patch.object(cli, "_assert_slot_contents"),
        ):
            findings = finish_dry_run.inspect_slot(SimpleNamespace(), record)
        self.assertEqual(len(findings), 1)
        self.assertEqual(findings[0][0], "inspection incomplete")
        self.assertIn("no complete storage authority", findings[0][1])

    def test_mounted_image_and_running_program_block_inspection(self):
        image_mount = self.slot / "image"
        mount = cli._MountEntry(21, 11, image_mount, b"/", "ext4", b"", (7, 1), b"/dev/loop1")
        record = SimpleNamespace(slot="slot")
        with (
            patch.object(cli, "_record_slot_directory", return_value=self.slot),
            patch.object(cli, "_read_self_mount_entries", return_value=(mount,)),
            patch.object(cli, "_capture_process_path_census", return_value=SimpleNamespace(
                matches=((98765, str(self.slot), "cwd", str(self.slot)),),
            )),
            patch.object(finish_dry_run, "_container_holders", return_value=[]),
            patch.object(cli, "_assert_record_paths") as read_checkout,
        ):
            findings = finish_dry_run.inspect_slot(SimpleNamespace(), record)
        self.assertIn(("mount", f"{image_mount} (/dev/loop1)"), findings)
        self.assertTrue(any(kind == "running program" and "98765" in line for kind, line in findings))
        read_checkout.assert_not_called()

    def test_stopped_containers_are_included(self):
        ids = [str(i) * 64 for i in range(1, 5)]
        records = [{
            "Id": item, "State": {"Status": "exited"},
            "Mounts": [{"Source": str(self.slot / "cache" if i < 3 else self.base / "other")}],
        } for i, item in enumerate(ids)]
        with (
            patch.object(finish_dry_run.shutil, "which", return_value="/usr/bin/podman"),
            patch.object(finish_dry_run.subprocess, "run", side_effect=[
                subprocess.CompletedProcess([], 0, stdout="\n".join(ids)),
                subprocess.CompletedProcess([], 0, stdout=json.dumps(records)),
            ]) as podman,
        ):
            findings = finish_dry_run._container_holders(self.slot)
        self.assertEqual(len(findings), 3)
        for (label, detail), item in zip(findings, ids[:3], strict=True):
            self.assertEqual(label, "container mount")
            self.assertIn(item, detail)
        self.assertIn("--all", podman.call_args_list[0].args[0])

    def test_dry_run_reports_yes_or_no_without_owner_arguments(self):
        for findings, code, word in (([], 0, "YES"), ([("ignored file", "result")], 1, "NO")):
            with self.subTest(word=word):
                stream = io.StringIO()
                record = SimpleNamespace(slot="slot")
                with (
                    redirect_stdout(stream),
                    patch.object(cli, "_load_config"),
                    patch.object(cli, "_load_active", return_value=SimpleNamespace(slots=[record])),
                    patch.object(cli.slotimage, "box_kind", return_value=None),
                    patch.object(finish_dry_run, "inspect_slot", return_value=findings),
                ):
                    self.assertEqual(cli.main(["finish", "slot", "--dry-run"]), code)
                self.assertIn(word + ": slot slot", stream.getvalue())
        with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as exc:
            cli.main(["finish", "slot", "--dry-run", "--discard-ignored"])
        self.assertEqual(exc.exception.code, 2)
        with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as exc:
            cli.main(["finish", "slot"])
        self.assertEqual(exc.exception.code, 2)
