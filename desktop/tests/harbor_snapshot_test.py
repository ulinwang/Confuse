import hashlib
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "harbor"))
from sources import snapshot


class HarborSnapshotTest(unittest.TestCase):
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
