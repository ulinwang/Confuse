"""Keep minimal provider handles so a canceled Confuse run can be cleaned up."""
import asyncio
import hashlib
import json
import re
import subprocess

from docker_env import docker_subprocess_env
from harbor.environments.daytona import DaytonaEnvironment
from harbor.environments.docker.docker import DockerEnvironment, _sanitize_docker_compose_project_name
from harbor.environments.e2b import E2BEnvironment
from harbor.environments.modal import ModalEnvironment

ENVIRONMENTS = {"docker": "OwnedDocker", "modal": "OwnedModal", "daytona": "OwnedDaytona", "e2b": "OwnedE2B"}


def environment_class(provider):
    return f"owned:{ENVIRONMENTS[provider]}"


def record(environment, provider, handle):
    digest = hashlib.sha256(handle.encode()).hexdigest()[:24]
    receipt = environment.trial_paths.trial_dir / f".confuse-owned-{digest}.json"
    temporary = receipt.with_suffix(".tmp")
    temporary.write_text(json.dumps({"provider": provider, "id": handle}))
    temporary.replace(receipt)
    return receipt


class OwnedDocker(DockerEnvironment):
    def __init__(self, environment_dir, environment_name, session_id, trial_paths, task_env_config, **kwargs):
        # Compose also uses its project name in image tags. Task names can
        # contain characters that are valid on disk but invalid in a tag.
        identity = f"{trial_paths.trial_dir}\0{session_id}".encode()
        project = f"confuse-{hashlib.sha256(identity).hexdigest()[:24]}"
        super().__init__(environment_dir, environment_name, project, trial_paths, task_env_config, **kwargs)

    def _compose_env_vars(self, include_os_env=True):
        # Task and agent variables are delivered inside containers by Harbor.
        # Only trusted inputs belong to the Compose CLI's own environment.
        env = docker_subprocess_env() if include_os_env else {}
        env.update(self._compose_infra_env_vars())
        if self._windows_container_name:
            env["HARBOR_CONTAINER_NAME"] = self._windows_container_name
        return env

    async def start(self, force_build):
        name = _sanitize_docker_compose_project_name(self.session_id)
        self.confuse_receipt = record(self, "docker", name)
        await super().start(force_build)

    async def stop(self, delete):
        await super().stop(delete)
        if delete and hasattr(self, "confuse_receipt"):
            await cleanup_owned("docker", _sanitize_docker_compose_project_name(self.session_id))
            self.confuse_receipt.unlink(missing_ok=True)


class OwnedModal(ModalEnvironment):
    async def _create_sandbox(self, **kwargs):
        sandbox = await super()._create_sandbox(**kwargs)
        self.confuse_receipt = record(self, "modal", sandbox.object_id)
        return sandbox

    async def _terminate_sandbox(self):
        await super()._terminate_sandbox()
        if hasattr(self, "confuse_receipt"):
            self.confuse_receipt.unlink(missing_ok=True)


class OwnedDaytona(DaytonaEnvironment):
    async def _create_sandbox(self, *args, **kwargs):
        try:
            return await super()._create_sandbox(*args, **kwargs)
        finally:
            if self._sandbox is not None:
                record(self, "daytona", self._sandbox.id)


class OwnedE2B(E2BEnvironment):
    async def _create_sandbox(self):
        await super()._create_sandbox()
        self.confuse_receipt = record(self, "e2b", self._sandbox.sandbox_id)

    async def _stop_sandbox(self):
        await super()._stop_sandbox()
        if hasattr(self, "confuse_receipt"):
            self.confuse_receipt.unlink(missing_ok=True)


def docker_cleanup(project):
    env = docker_subprocess_env()
    for list_args, remove_args in [
        (["container", "ls", "-aq"], ["container", "rm", "-f"]),
        (["network", "ls", "-q"], ["network", "rm"]),
        (["volume", "ls", "-q"], ["volume", "rm"]),
    ]:
        ids = subprocess.run(
            ["docker", *list_args, "--filter", f"label=com.docker.compose.project={project}"],
            env=env, capture_output=True, text=True, check=True, timeout=8,
        ).stdout.split()
        if ids:
            subprocess.run(["docker", *remove_args, *ids], env=env, capture_output=True, check=True, timeout=8)


async def cleanup_owned(provider, handle):
    if not re.fullmatch(r"[a-zA-Z0-9_-]{1,200}", handle):
        raise ValueError("Invalid run sandbox handle")
    if provider == "docker":
        await asyncio.to_thread(docker_cleanup, handle)
    elif provider == "e2b":
        from e2b import AsyncSandbox
        return await AsyncSandbox.kill(handle, request_timeout=10)
    elif provider == "modal":
        from modal import Sandbox
        from modal.exception import NotFoundError
        try:
            sandbox = await Sandbox.from_id.aio(handle)
            await sandbox.terminate.aio()
        except NotFoundError:
            return False
    elif provider == "daytona":
        from daytona import AsyncDaytona, DaytonaNotFoundError
        try:
            async with AsyncDaytona() as client:
                sandbox = await client.get(handle, request_timeout=10)
                await client.delete(sandbox, timeout=15, wait=True)
        except DaytonaNotFoundError:
            return False
    else:
        raise ValueError("Unknown run sandbox provider")
    return True
