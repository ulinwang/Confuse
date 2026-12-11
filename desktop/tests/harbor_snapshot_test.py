import hashlib
import os
from pathlib import Path
import stat
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "harbor"))
from docker_env import docker_subprocess_env
from sources import contained_path, has_compose_interpolation, snapshot, validate_task


class HarborSnapshotTest(unittest.TestCase):
    def test_compose_interpolation_is_rejected_and_escaped_dollars_are_literal(self):
        for value in ("${SAMPLE_INPUT}", "$SAMPLE_INPUT", "prefix$_SAMPLE", "$$$SAMPLE_INPUT"):
            with self.subTest(value=value):
                self.assertTrue(has_compose_interpolation(value))
        for value in ("plain value", "$$SAMPLE_INPUT", "$${SAMPLE_INPUT}", "a price of $5"):
            with self.subTest(value=value):
                self.assertFalse(has_compose_interpolation(value))

    def test_docker_child_keeps_only_its_host_configuration(self):
        expected = {"PATH": "/usr/bin", "DOCKER_HOST": "unix:///tmp/example.sock"}
        with patch.dict(os.environ, {**expected, "CONFUSE_MODEL_KEY": "fixture-only",
                                    "CONFUSE_SANDBOX_KEY": "fixture-only", "COMPOSE_ENV_FILES": "ignored"},
                        clear=True):
            self.assertEqual(expected, docker_subprocess_env())
            self.assertEqual("fixture-only", os.environ["CONFUSE_MODEL_KEY"])

    def test_compose_paths_are_relative_to_the_resolved_snapshot_directory(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            original = root / "original"
            original.mkdir()
            alias = root / "alias"
            alias.symlink_to(original, target_is_directory=True)
            (original / "external").symlink_to(root, target_is_directory=True)
            self.assertTrue(contained_path(alias, "Dockerfile"))
            self.assertFalse(contained_path(alias, "../Dockerfile"))
            self.assertFalse(contained_path(alias, "external/Dockerfile"))

    def test_preserves_empty_directories_and_checksums_their_names(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = root / "task"
            empty = source / "environment" / "nested" / "empty"
            empty.mkdir(parents=True)
            (source / "environment" / "Dockerfile").write_text("COPY nested/empty /opt/empty\n")
            destination = root / "snapshot"

            first = snapshot(source, destination)
            self.assertTrue((destination / "environment/nested/empty").is_dir())
            self.assertEqual(first, snapshot(destination))
            empty.rename(empty.with_name("renamed"))
            self.assertNotEqual(first, snapshot(source))

    def test_an_omitted_agent_timeout_only_affects_domestic_eligibility(self):
        task = SimpleNamespace(
            agent=SimpleNamespace(timeout_sec=None),
            verifier=SimpleNamespace(timeout_sec=600),
            environment=SimpleNamespace(
                os=SimpleNamespace(value="linux"), network_mode=SimpleNamespace(value="public"),
                gpus=None, tpu=None, allowed_hosts=[], docker_image="fixture:1",
                cpus=1, memory_mb=512, storage_mb=1024,
            ),
        )
        modules = {
            "harbor.models.task.task": SimpleNamespace(Task=SimpleNamespace(is_valid_dir=lambda _: True)),
            "harbor.models.task.config": SimpleNamespace(TaskConfig=SimpleNamespace(model_validate=lambda _: task)),
        }
        with tempfile.TemporaryDirectory() as temporary, patch.dict(sys.modules, modules):
            folder = Path(temporary)
            (folder / "task.toml").write_text("")
            for timeout, compatible in [(None, False), (2400, True), (2401, False)]:
                with self.subTest(timeout=timeout):
                    task.agent.timeout_sec = timeout
                    self.assertEqual(validate_task(folder, "fixture")["domestic"], compatible)

    def test_can_verify_a_preexisting_file_only_checksum(self):
        with tempfile.TemporaryDirectory() as temporary:
            task = Path(temporary)
            (task / "empty").mkdir()
            path = b"instruction.md"
            body = b"Write a greeting.\n"
            (task / path.decode()).write_bytes(body)
            expected = hashlib.sha256(
                len(path).to_bytes(4, "big") + path + len(body).to_bytes(8, "big") + b"\0\0" + body
            ).hexdigest()
            self.assertEqual(expected, snapshot(task, version=1))
            self.assertNotEqual(expected, snapshot(task))

    def test_preserves_task_permissions_and_checksums_permission_changes(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            task = root / "task"
            folder = task / "assets"
            folder.mkdir(parents=True)
            data = folder / "data.txt"
            data.write_text("readable in the container\n")
            data.chmod(0o644)
            folder.chmod(0o555)
            task.chmod(0o750)
            destination = root / "copy"

            manifest = snapshot(task, destination)
            self.assertEqual(manifest, snapshot(destination))
            self.assertEqual(0o750, stat.S_IMODE(destination.stat().st_mode))
            self.assertEqual(0o555, stat.S_IMODE((destination / "assets").stat().st_mode))
            self.assertEqual(0o644, stat.S_IMODE((destination / "assets/data.txt").stat().st_mode))

            # v2 only covered directory names and file executable bits.
            legacy = snapshot(destination, version=2)
            (destination / "assets/data.txt").chmod(0o600)
            self.assertNotEqual(manifest, snapshot(destination))
            self.assertEqual(legacy, snapshot(destination, version=2))
            (destination / "assets/data.txt").chmod(0o644)
            (destination / "assets").chmod(0o700)
            self.assertNotEqual(manifest, snapshot(destination))
            self.assertEqual(legacy, snapshot(destination, version=2))


if __name__ == "__main__":
    unittest.main()
