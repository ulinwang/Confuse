"""Host environment for Confuse's local Docker CLI processes."""
import os

DOCKER_HOST_ENV = ("PATH", "HOME", "TMPDIR", "LANG", "DOCKER_HOST", "DOCKER_CONFIG")


def docker_subprocess_env():
    return {name: os.environ[name] for name in DOCKER_HOST_ENV if name in os.environ}
