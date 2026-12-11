from io import BytesIO
from pathlib import Path
import sys
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "harbor"))
from task_archive import ARCHIVE_LIMIT, download_archive, extract_task_archive


class HarborArchiveTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.archive = Path(temporary.name) / "task.tar.gz"
        self.target = Path(temporary.name) / "task"

    def make_archive(self, entries):
        with tarfile.open(self.archive, "w:gz") as archive:
            for name, content in entries:
                member = tarfile.TarInfo(name)
                if content is None:
                    member.type = tarfile.DIRTYPE
                    member.mode = 0o755
                    archive.addfile(member)
                else:
                    member.mode = 0o755
                    member.size = len(content)
                    archive.addfile(member, BytesIO(content))

    def test_keeps_regular_files_empty_directories_and_executable_bits(self):
        script = b"echo"
        self.make_archive([(".", None), ("empty", None), ("nested/solve.sh", script)])
        extract_task_archive(self.archive, self.target, byte_limit=len(script), entry_limit=3)
        self.assertEqual((self.target / "nested/solve.sh").read_bytes(), script)
        self.assertTrue((self.target / "nested/solve.sh").stat().st_mode & 0o111)
        self.assertTrue((self.target / "empty").is_dir())

    def test_rejects_next_file_before_the_total_byte_budget_is_exceeded(self):
        self.make_archive([("first", b"12345"), ("second", b"6789")])
        with self.assertRaisesRegex(ValueError, ARCHIVE_LIMIT):
            extract_task_archive(self.archive, self.target, byte_limit=8, entry_limit=10)
        self.assertEqual((self.target / "first").read_bytes(), b"12345")
        self.assertFalse((self.target / "second").exists())

    def test_counts_directories_even_when_the_tar_omits_their_headers(self):
        self.make_archive([("kept", None), ("one/two/file", b"x")])
        with self.assertRaisesRegex(ValueError, ARCHIVE_LIMIT):
            extract_task_archive(self.archive, self.target, byte_limit=8, entry_limit=3)
        self.assertTrue((self.target / "kept").is_dir())
        self.assertFalse((self.target / "one").exists())

    def test_counts_duplicate_members_even_if_they_leave_one_path(self):
        self.make_archive([(".", None), ("example", b"1"), ("example", b"2")])
        with self.assertRaisesRegex(ValueError, ARCHIVE_LIMIT):
            extract_task_archive(self.archive, self.target, byte_limit=8, entry_limit=1)
        self.assertEqual((self.target / "example").read_bytes(), b"1")


class HarborDownloadTest(unittest.IsolatedAsyncioTestCase):
    async def test_unknown_download_size_is_bounded_and_the_response_is_closed(self):
        async def chunks(**_):
            yield b"first"
            yield b"second"

        grant = SimpleNamespace(protocol="http", method="GET", archive_member=None,
                                url="https://storage.example.test/task.tar.gz", headers={}, size_bytes=None)
        response = SimpleNamespace(aiter_raw=chunks, raise_for_status=Mock(), aclose=AsyncMock())
        client = AsyncMock()
        client.__aenter__.return_value = client
        client.send.return_value = response
        module = SimpleNamespace(AsyncClient=Mock(return_value=client), Request=Mock(), HTTPError=RuntimeError)
        with tempfile.TemporaryDirectory() as temporary, patch.dict(sys.modules, {"httpx": module}):
            archive = Path(temporary) / "task.tar.gz"
            grant.size_bytes = 9
            with self.assertRaisesRegex(ValueError, ARCHIVE_LIMIT):
                await download_archive(grant, archive, 8)
            module.AsyncClient.assert_not_called()

            grant.size_bytes = None
            with self.assertRaisesRegex(ValueError, ARCHIVE_LIMIT):
                await download_archive(grant, archive, 8)
            self.assertEqual(archive.read_bytes(), b"first")
        response.aclose.assert_awaited_once()
        client.send.assert_awaited_once_with(module.Request.return_value, auth=None, stream=True)
