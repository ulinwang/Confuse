"""Harbor environment adapter for explicitly bound E2B-compatible templates."""
import asyncio
import json
import os
from pathlib import Path
import shlex
import sys
import tarfile
import tempfile
from uuid import uuid4

from harbor.environments.base import BaseEnvironment, ExecResult
from harbor.environments.capabilities import EnvironmentCapabilities
from harbor.environments.definition import parse_dockerfile_workdir
from harbor.models.task.config import NetworkMode, TaskOS

ROOT = Path(__file__).resolve().parent
MAX_TRANSFER = 256 * 1024 * 1024
KEY = os.environ.pop("CONFUSE_SANDBOX_KEY", None)


async def worker(profile, **request):
    if not KEY:
        raise RuntimeError("Domestic sandbox credential is unavailable")
    env = {name: os.environ[name] for name in ("PATH", "HOME", "TMPDIR") if name in os.environ}
    env["CONFUSE_SANDBOX_KEY"] = KEY
    child = await asyncio.create_subprocess_exec(
        sys.executable, "-I", str(ROOT / "domestic_worker.py"), env=env,
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
    )
    stdout = b""
    try:
        stdout, _ = await child.communicate(json.dumps({"profile": profile, "request": request}).encode())
        response = json.loads(stdout)
    except asyncio.CancelledError:
        # Finish allocation so that its receipt is available to the cleanup path.
        if child.returncode is None and request["op"] != "start":
            child.kill()
        await child.wait()
        raise
    except (ValueError, UnicodeDecodeError):
        raise RuntimeError("The sandbox compatibility process did not respond") from None
    if "error" in response:
        raise RuntimeError(response["error"])
    return response["result"]


class DomesticEnvironment(BaseEnvironment):
    def __init__(self, *args, profile, bindings, **kwargs):
        self.profile = profile
        self.bindings = bindings
        self.sandbox = None
        super().__init__(*args, **kwargs)
        self.receipt = self.trial_paths.trial_dir / ".confuse-sandbox.json"
        self.binding = bindings.get(self.environment_dir.parent.name)
        if self.binding is None:
            raise ValueError("No template binding for this task")
        self.root_directory = self.task_env_config.workdir or parse_dockerfile_workdir(self.environment_dir / "Dockerfile")
        if self.root_directory and "$" in self.root_directory:
            self.root_directory = None

    @staticmethod
    def type():
        return "confuse-domestic"

    @property
    def capabilities(self):
        return EnvironmentCapabilities()

    def _validate_definition(self):
        if self.task_env_config.os != TaskOS.LINUX or self.task_env_config.network_mode != NetworkMode.PUBLIC:
            raise ValueError("Choose another environment for this OS or network policy")
        if self.extra_docker_compose_paths or any(self.environment_dir.glob("*compose*.y*ml")):
            raise ValueError("Choose another environment for a task with Docker Compose")

    def _remote(self, path):
        return path if path.startswith("/") else (self.root_directory or "/home/user").rstrip("/") + "/" + path

    async def start(self, force_build):
        if force_build:
            raise ValueError("Domestic environments use prebuilt templates")
        # The server bounds each sandbox's lifetime even if the Mac loses power.
        self.sandbox = await worker(self.profile, op="start", receipt=str(self.receipt), lifetime=3600)
        try:
            if self.root_directory is None:
                # Use the template's working directory as seen by its default user.
                cwd = await self.exec("pwd", timeout_sec=20)
                directories = cwd.stdout.splitlines()
                if cwd.return_code or len(directories) != 1 or not directories[0].startswith("/"):
                    raise ValueError("The template must provide Linux, bash and tar and a compatible working directory")
                self.root_directory = directories[0]
            probe = await self.exec(
                "uname -s && command -v bash >/dev/null && command -v tar >/dev/null && "
                "nproc && awk '/^MemTotal:/ {print $2}' /proc/meminfo "
                "&& df -Pk . | awk 'NR==2 {print $4}' && pwd",
                cwd=self.root_directory, user="root", timeout_sec=20,
            )
            fields = probe.stdout.splitlines()
            if probe.return_code or len(fields) != 5 or fields[0] != "Linux" or not fields[4].startswith("/"):
                raise ValueError("The template must provide Linux, bash and tar and a compatible working directory")
            self.root_directory = fields[4]
            cpu, memory, disk = (int(value) for value in fields[1:4])
            for actual, required in zip((cpu, memory / 1024, disk / 1024),
                                        (self.binding["cpus"], self.binding["memoryMb"], self.binding["storageMb"])):
                if required is not None and actual < required:
                    raise ValueError("The template cannot supply the task's requested CPU, memory or disk")
            digest = self.binding.get("digest")
            if digest:
                result = await self.exec("cat /etc/confuse-image-digest", user="root", timeout_sec=10)
                if result.return_code or result.stdout.strip() != digest:
                    raise ValueError("Template image digest mismatch. Set /etc/confuse-image-digest in the template.")
            await self._upload_environment_dir_after_start()
        except BaseException:
            await self.stop(delete=True)
            raise

    async def stop(self, delete):
        if not self.sandbox and self.receipt.is_file():
            self.sandbox = json.loads(self.receipt.read_text())["id"]
        if self.sandbox:
            await worker(self.profile, op="stop", sandbox=self.sandbox)
            self.receipt.unlink(missing_ok=True)
            self.sandbox = None

    async def exec(self, command, cwd=None, env=None, timeout_sec=None, user=None):
        effective_user = self._resolve_user(user)
        cwd = cwd or self.root_directory
        result = await worker(
            self.profile, op="exec", sandbox=self.sandbox, command="bash -lc " + shlex.quote(command),
            cwd=cwd, env=self._merge_env(env), timeout=max(1, int(timeout_sec or 600)),
            user=str(effective_user) if effective_user is not None else None,
        )
        return ExecResult(**result)

    async def upload_file(self, source_path, target_path):
        source = Path(source_path)
        target = self._remote(target_path)
        await worker(self.profile, op="put", sandbox=self.sandbox, local=str(source), remote=target)
        await self._checked(f"chmod {source.stat().st_mode & 0o777:o} {shlex.quote(target)}")

    async def upload_dir(self, source_dir, target_dir):
        with tempfile.TemporaryDirectory() as temp:
            archive = Path(temp) / "upload.tar.gz"
            with tarfile.open(archive, "w:gz") as bundle:
                for child in Path(source_dir).iterdir():
                    bundle.add(child, arcname=child.name)
            remote = f"/tmp/confuse-{uuid4().hex}.tgz"
            target = shlex.quote(self._remote(target_dir))
            await worker(self.profile, op="put", sandbox=self.sandbox, local=str(archive), remote=remote)
            try:
                await self._checked(f"mkdir -p -- {target} && tar -xzf {remote} --no-same-owner -C {target}")
            finally:
                await self._checked(f"rm -f -- {remote}")

    async def download_file(self, source_path, target_path):
        target = Path(target_path)
        target.parent.mkdir(parents=True, exist_ok=True)
        remote = self._remote(source_path)
        await self._bounded_download(remote, target)

    async def download_dir(self, source_dir, target_path):
        remote = f"/tmp/confuse-{uuid4().hex}.tgz"
        with tempfile.TemporaryDirectory() as temp:
            archive = Path(temp) / "download.tar.gz"
            try:
                await self._checked(f"tar -czf {remote} -C {shlex.quote(self._remote(source_dir))} .")
                await self._bounded_download(remote, archive)
                with tarfile.open(archive) as bundle:
                    accepted = []
                    total = 0
                    for entry in bundle:
                        total += entry.size
                        if len(accepted) >= 30_000 or total > MAX_TRANSFER:
                            raise ValueError("Sandbox output exceeds extraction limits")
                        if entry.isfile() or entry.isdir():
                            accepted.append(entry)
                    Path(target_path).mkdir(parents=True, exist_ok=True)
                    bundle.extractall(target_path, members=accepted, filter="data")
            finally:
                await self._checked(f"rm -f -- {remote}")

    async def _bounded_download(self, remote, target):
        size = await self._checked(f"wc -c < {shlex.quote(remote)}")
        if int(size.strip()) > MAX_TRANSFER:
            raise ValueError("Sandbox output exceeds the download size limit")
        await worker(self.profile, op="get", sandbox=self.sandbox, local=str(target), remote=remote, maxBytes=MAX_TRANSFER)

    async def _checked(self, command):
        result = await self.exec(command, user="root", timeout_sec=120)
        if result.return_code:
            raise RuntimeError("Sandbox file transfer or resource probe failed")
        return result.stdout
