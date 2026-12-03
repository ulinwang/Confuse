import hashlib
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "harbor"))
from docker_env import docker_subprocess_env
from sources import contained_path, has_compose_interpolation, snapshot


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


if __name__ == "__main__":
    unittest.main()
