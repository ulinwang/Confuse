import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "harbor"))
import runner


class HarborCleanupTest(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def spec(self, provider, profile=None):
        (self.root / "spec.json").write_text(json.dumps({"provider": provider, "profile": profile}))

    def receipt(self, name, fields, domestic=False):
        folder = self.root / "job" / name
        folder.mkdir(parents=True)
        filename = ".confuse-sandbox.json" if domestic else ".confuse-owned-0123456789abcdef01234567.json"
        path = folder / filename
        path.write_text(json.dumps({"id": name, **fields}))
        return path

    async def cleanup(self, replacement=None, confirmed=False):
        return await runner.cleanup(self.root, parallelism=1, timeout=2,
                                    replacement_profile=replacement, confirmed_absent=confirmed)

    async def test_attempts_each_receipt_and_retries_only_failures(self):
        self.spec("e2b")
        blocked = self.receipt("blocked", {"provider": "e2b"})
        healthy = self.receipt("healthy", {"provider": "e2b"})
        gone = self.receipt("gone", {"provider": "e2b"})
        attempts = []

        async def release(provider, name):
            self.assertEqual("e2b", provider)
            attempts.append(name)
            if name == "blocked":
                raise RuntimeError("simulated provider failure")
            return name != "gone"

        with patch.dict(sys.modules, {"owned": SimpleNamespace(cleanup_owned=release)}):
            result = await self.cleanup()
        self.assertCountEqual(attempts, ["blocked", "healthy", "gone"])
        self.assertEqual({"credentialsVerified": True, "failed": 1, "unconfirmedAbsent": 0}, result)
        self.assertTrue(blocked.exists())
        self.assertFalse(healthy.exists() or gone.exists())

        release = AsyncMock(return_value=True)
        with patch.dict(sys.modules, {"owned": SimpleNamespace(cleanup_owned=release)}):
            self.assertEqual(0, (await self.cleanup())["failed"])
        release.assert_awaited_once_with("e2b", "blocked")
        self.assertFalse(blocked.exists())

    async def test_replacement_uses_bound_profile_and_requires_confirmation_for_absence(self):
        profile = {"provider": "aliyun", "region": "cn-beijing", "template": "previous-template"}
        self.spec("aliyun", profile)
        stopped = self.receipt("already-removed", {"profile": profile}, domestic=True)
        verify = AsyncMock(return_value=True)
        release = AsyncMock(return_value=False)
        with patch.object(runner, "test_profile", verify), patch.dict(sys.modules, {"domestic": SimpleNamespace(worker=release)}):
            wrong_region = {**profile, "region": "cn-shanghai"}
            self.assertFalse((await self.cleanup(wrong_region, confirmed=True))["credentialsVerified"])
            verify.assert_not_awaited()
            release.assert_not_awaited()

            verify.side_effect = RuntimeError("invalid credential")
            self.assertFalse((await self.cleanup(profile, confirmed=True))["credentialsVerified"])
            release.assert_not_awaited()
            self.assertTrue(stopped.exists())

            verify.side_effect = None
            self.assertEqual(1, (await self.cleanup(profile))["unconfirmedAbsent"])
            self.assertTrue(stopped.exists())
            release.assert_awaited_once_with(profile, op="stop", sandbox="already-removed")

            self.assertEqual(0, (await self.cleanup(profile, confirmed=True))["unconfirmedAbsent"])
            self.assertFalse(stopped.exists())
