"""Private entry point used by the Confuse desktop backend."""
import asyncio
import contextlib
import fcntl
import importlib.metadata
import io
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import threading

ROOT = Path(__file__).resolve().parent
sys.path[:0] = [str(ROOT / "packages"), str(ROOT)]
sys.dont_write_bytecode = True

from docker_env import docker_subprocess_env

PACKAGE_VERSION = "0.27.0"
TARBALL = "20261124"
TELEMETRY_SETTINGS = {
    "DO_NOT_TRACK": "1",
    "HARBOR_TELEMETRY": "off",
    "LITELLM_TELEMETRY": "False",
    "HF_HUB_DISABLE_TELEMETRY": "1",
}
os.environ.update(TELEMETRY_SETTINGS)


def process(command, seconds=10):
    return subprocess.run(command, env=docker_subprocess_env(), capture_output=True, text=True,
                          check=False, timeout=seconds)


def check_docker():
    docker = shutil.which("docker")
    if not docker:
        return "missing-cli"
    try:
        version = process([docker, "info", "--format", "{{.ServerVersion}}"], 7)
        compose = process([docker, "compose", "version"], 7)
    except subprocess.TimeoutExpired:
        return "engine-offline"
    if version.returncode:
        return "engine-offline"
    if compose.returncode:
        return "missing-compose"
    return "ready"


async def test_profile(profile):
    provider = profile["provider"]
    if provider == "modal":
        import modal
        await asyncio.to_thread(modal.Client.from_env().hello)
    elif provider == "daytona":
        from daytona import Daytona, ListSandboxesQuery
        await asyncio.to_thread(lambda: next(Daytona().list(ListSandboxesQuery(limit=1), request_timeout=12), None))
    elif provider == "e2b":
        from e2b import Sandbox
        await asyncio.to_thread(lambda: Sandbox.list(limit=1, request_timeout=12).next_items())
    else:
        from domestic import worker
        await worker(profile, op="test")
    return True


def model_agent(spec):
    from harbor.models.trial.config import AgentConfig
    if spec["agent"] == "oracle":
        return AgentConfig(name="oracle")
    model = spec["model"]
    return AgentConfig(
        name=spec["agent"],
        model_name=model["name"],
        skip_model_parsing=True,
        base_url=model["base"],
        model_api_key_name="CONFUSE_MODEL_KEY" if model["hasKey"] else None,
        model_api_format=model["format"],
    )


async def execute(root):
    from harbor.job import Job
    from harbor.models.job.config import JobConfig
    from harbor.models.trial.config import EnvironmentConfig, TaskConfig
    from sources import snapshot, validate_task_files

    spec = json.loads((root / "spec.json").read_text())
    source = root / "snapshot"
    manifest = json.loads((source / "manifest.json").read_text())
    provider = spec["provider"]
    tasks = []
    for entry in manifest["tasks"]:
        task = source / "tasks" / entry["name"]
        if snapshot(task, version=manifest.get("checksumVersion", 1)) != entry["checksum"]:
            raise ValueError("The saved task snapshot changed")
        if provider == "docker":
            validate_task_files(task, entry["name"])
        tasks.append(TaskConfig(path=task, source=manifest["label"]))
    profile = spec.get("profile")
    if provider == "docker" and check_docker() != "ready":
        raise ValueError("Start Docker Desktop and check Docker Compose")
    if provider in {"docker", "modal", "daytona", "e2b"}:
        from owned import environment_class
        environment = EnvironmentConfig(import_path=environment_class(provider))
    else:
        if not all(item["domestic"] for item in manifest["tasks"]):
            raise ValueError("Choose another environment for the selected task configuration")
        from domestic import DomesticEnvironment
        environment = EnvironmentConfig(
            import_path=f"{DomesticEnvironment.__module__}:{DomesticEnvironment.__name__}",
            kwargs={"profile": profile, "bindings": {item["name"]: item for item in manifest["tasks"]}},
        )
    config = JobConfig(
        job_name="job", jobs_dir=root, tasks=tasks, agents=[model_agent(spec)],
        n_attempts=spec["attempts"], n_concurrent_trials=spec["concurrency"],
        quiet=True, environment=environment,
    )
    result = await (await Job.create(config)).run()
    return 1 if result.stats.n_errored_trials or result.stats.n_cancelled_trials else 0


def cleanup_receipts(root):
    job = root / "job"
    if job.is_symlink():
        raise ValueError("Invalid Harbor output directory")
    for folder in job.glob("*"):
        if not folder.is_dir() or folder.is_symlink():
            continue
        for receipt in folder.glob(".confuse-*.json"):
            domestic = receipt.name == ".confuse-sandbox.json"
            owned = re.fullmatch(r"\.confuse-owned-[a-fA-F0-9]{24}\.json", receipt.name)
            if (domestic or owned) and not receipt.is_symlink() and receipt.is_file():
                yield receipt


async def release_receipt(receipt, spec):
    info = json.loads(receipt.read_text())
    if receipt.name == ".confuse-sandbox.json":
        profile = spec["profile"]
        if info["profile"] != profile or profile["provider"] != spec["provider"]:
            raise ValueError("Domestic sandbox receipt does not match the run")
        from domestic import worker
        return await worker(profile, op="stop", sandbox=info["id"])
    if info["provider"] != spec["provider"]:
        raise ValueError("Sandbox receipt does not match the run")
    from owned import cleanup_owned
    return await cleanup_owned(spec["provider"], info["id"])


async def cleanup(root, *, parallelism, timeout, replacement_profile, confirmed_absent):
    spec = json.loads((root / "spec.json").read_text())
    receipts = list(cleanup_receipts(root))
    if replacement_profile is not None and receipts:
        try:
            profile = spec["profile"]
            if profile != replacement_profile or profile["provider"] != spec["provider"]:
                raise ValueError("Sandbox profile does not match the run")
            await asyncio.wait_for(test_profile(profile), timeout)
        except Exception:
            return {"credentialsVerified": False, "failed": len(receipts), "unconfirmedAbsent": 0}

    slots = asyncio.Semaphore(parallelism)

    async def attempt(receipt):
        async with slots:
            try:
                found = await asyncio.wait_for(release_receipt(receipt, spec), timeout)
                if found is False and replacement_profile is not None and not confirmed_absent:
                    return "unconfirmed"
                receipt.unlink(missing_ok=True)
                return "released"
            except Exception:
                return "failed"

    outcomes = await asyncio.gather(*(attempt(receipt) for receipt in receipts))
    return {"credentialsVerified": True, "failed": outcomes.count("failed"),
            "unconfirmedAbsent": outcomes.count("unconfirmed")}


def public_error(error):
    if isinstance(error, ValueError) and type(error) is ValueError:
        message = str(error).splitlines()[0:1]
        if message:
            return message[0][:400]
    return f"Harbor {type(error).__name__}. Check the selected source or credentials."


async def query(operation, data):
    if operation == "doctor":
        return {"version": importlib.metadata.version("harbor"), "docker": check_docker()}
    if operation == "test-profile":
        return await test_profile(data)
    if operation == "prepare-source":
        from sources import prepare
        return await prepare(data, Path(data["root"]), ROOT / "smoke")
    if operation == "materialize":
        from sources import materialize
        return await materialize(Path(data["preview"]), Path(data["source"]), data["tasks"])
    if operation == "cleanup":
        return await cleanup(Path(data["root"]), parallelism=data["parallelism"], timeout=data["attemptSeconds"],
                             replacement_profile=data["replacementProfile"], confirmed_absent=data["confirmedAbsent"])
    raise ValueError("Unknown Harbor operation")


def supervised_run(root):
    def monitor_parent():
        # Losing the Rust parent's pipe also covers an abrupt backend exit.
        if os.read(sys.stdin.fileno(), 1) == b"":
            os.kill(os.getpid(), signal.SIGINT)

    with (root / ".running.lock").open("ab") as lease:
        fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
        threading.Thread(target=monitor_parent, daemon=True).start()
        return asyncio.run(execute(root))


def main():
    operation = sys.argv[1]
    if operation == "version":
        actual = importlib.metadata.version("harbor")
        if actual != PACKAGE_VERSION or sys.version_info[:3] != (3, 12, 16):
            raise SystemExit(f"Unexpected runtime: Harbor {actual}, Python {sys.version.split()[0]}")
        print(f"Harbor {actual}, CPython {sys.version.split()[0]} ({TARBALL})")
        return 0
    if operation == "run":
        return supervised_run(Path(sys.argv[2]))
    try:
        # Harbor progress and provider SDK output cannot corrupt this response.
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            result = asyncio.run(query(operation, json.load(sys.stdin)))
        print(json.dumps({"result": result}, ensure_ascii=False))
    except Exception as error:
        print(json.dumps({"error": public_error(error) if operation not in {"test-profile", "cleanup"}
                          else f"{type(error).__name__}. Check the credentials and provider availability."}))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
