"""Resolve only public Harbor registry entries and folders explicitly selected in Confuse."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import tomllib
from urllib.parse import urlsplit

DATASET = re.compile(r"(?P<name>[a-zA-Z0-9][\w.-]*(?:/[a-zA-Z0-9][\w.-]*)?)(?:@(?P<ref>[a-zA-Z0-9][\w.:-]*))?\Z", re.ASCII)
COMPOSE_KEYS = {"services", "name"}
SERVICE_KEYS = {
    "build", "image", "command", "entrypoint", "environment", "working_dir", "user",
    "init", "depends_on", "healthcheck", "profiles", "restart", "expose", "tmpfs",
    "cpus", "mem_limit", "shm_size", "platform", "deploy", "stop_grace_period",
}
BUILD_KEYS = {"context", "dockerfile", "target", "args", "platforms"}
COMPOSE_FILES = {"docker-compose.yaml", "docker-compose.yml", "compose.yaml", "compose.yml"}
COMPOSE_DOLLARS = re.compile(r"\$\$|\$(?=[{A-Za-z_])")
MAX_BYTES = 512 * 1024 * 1024
MAX_FILES = 30_000
CHECKSUM_VERSION = 3


def portable(name):
    return 0 < len(name) <= 160 and name not in {".", ".."} and not any(
        char in name for char in "/\\\x00\r\n"
    )


def write_json(path, value):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value, ensure_ascii=False))
    tmp.replace(path)


def entries(path, include_directories):
    count = size = 0
    for root, folders, files in os.walk(path, followlinks=False):
        folders.sort()
        directory = Path(root)
        for folder in folders[:]:
            entry = directory / folder
            if entry.is_symlink() or not entry.is_dir():
                raise ValueError("Tasks cannot contain symlinks or special files")
            if folder == ".git":
                folders.remove(folder)
            elif include_directories:
                count += 1
                if count > MAX_FILES:
                    raise ValueError("The task snapshot exceeds Confuse's size limit")
                yield entry, None
        for filename in sorted(files):
            entry = directory / filename
            info = entry.lstat()
            if not stat.S_ISREG(info.st_mode):
                raise ValueError("Tasks cannot contain symlinks or special files")
            if filename in {".git", ".DS_Store"}:
                continue
            size += info.st_size
            count += 1
            if count > MAX_FILES or size > MAX_BYTES:
                raise ValueError("The task snapshot exceeds Confuse's size limit")
            yield entry, info.st_size


def snapshot(path, destination=None, *, version=CHECKSUM_VERSION):
    root_mode = path.lstat().st_mode
    if not stat.S_ISDIR(root_mode):
        raise ValueError("Choose a regular task directory")
    if version not in (1, 2, CHECKSUM_VERSION):
        raise ValueError("Unsupported Harbor snapshot checksum")
    if destination is not None:
        destination.mkdir(parents=True, exist_ok=True)
    include_directories = version >= 2
    include_modes = version >= 3
    digest = hashlib.sha256()
    directory_modes = []
    if include_modes:
        mode = root_mode & 0o777
        digest.update(b"R" + mode.to_bytes(2, "big"))
        if destination is not None:
            directory_modes.append((destination, mode))
    for entry, size in entries(path, include_directories):
        rel = entry.relative_to(path)
        name = rel.as_posix().encode("utf-8")
        if size is None:
            digest.update(b"D" + len(name).to_bytes(4, "big") + name)
            if include_modes:
                mode = entry.lstat().st_mode & 0o777
                digest.update(mode.to_bytes(2, "big"))
            if destination is not None:
                target = destination / rel
                target.mkdir(exist_ok=True)
                if include_modes:
                    directory_modes.append((target, mode))
            continue
        with open(entry, "rb", opener=no_follow) as stream:
            info = os.fstat(stream.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_size != size:
                raise ValueError("The selected task changed while being copied")
            mode = info.st_mode & (0o777 if include_modes else 0o111)
            if include_directories:
                digest.update(b"F")
            digest.update(len(name).to_bytes(4, "big") + name + size.to_bytes(8, "big"))
            digest.update(mode.to_bytes(2, "big"))
            if destination is not None:
                target = destination / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                with target.open("xb") as output:
                    transfer(stream, digest, output, size)
                target.chmod(mode if include_modes else 0o600 | mode)
            else:
                transfer(stream, digest, None, size)
    # Copy children before restoring permissions on read-only directories.
    for directory, mode in reversed(directory_modes):
        directory.chmod(mode)
    return digest.hexdigest()


def no_follow(path, flags):
    return os.open(path, flags | os.O_NOFOLLOW | os.O_NONBLOCK)


def transfer(stream, digest, output, remaining):
    while remaining > 0:
        block = stream.read(min(remaining, 1024 * 1024))
        if not block:
            raise ValueError("The selected task changed while being copied")
        remaining -= len(block)
        digest.update(block)
        if output is not None:
            output.write(block)
    if stream.read(1):
        raise ValueError("The selected task changed while being copied")


def contained_path(base, value):
    path = Path(value)
    return not path.is_absolute() and ".." not in path.parts and (base / path).resolve().is_relative_to(base.resolve())


def has_compose_interpolation(value):
    return any(match[0] == "$" for match in COMPOSE_DOLLARS.finditer(value))


def validate_compose(path):
    import yaml

    raw = path.read_text()
    # Inspect decoded YAML scalars so escaped characters and aliases follow
    # the same validation as ordinary values. Compose treats $$ as literal.
    if len(raw) > 131_072 or any(
        isinstance(token, yaml.ScalarToken) and has_compose_interpolation(token.value)
        for token in yaml.scan(raw)
    ):
        raise ValueError("Compose interpolation and external configuration are unavailable")
    spec = yaml.safe_load(raw)
    if not isinstance(spec, dict) or set(spec) - COMPOSE_KEYS:
        raise ValueError("Compose requires a self-contained service definition")
    if not isinstance(spec.get("services"), dict):
        raise ValueError("Compose configuration has no services")
    for service in spec["services"].values():
        if not isinstance(service, dict) or set(service) - SERVICE_KEYS:
            raise ValueError("Compose uses settings outside the supported isolation boundary")
        env = service.get("environment", {})
        if (isinstance(env, list) and any(not isinstance(item, str) or "=" not in item for item in env)) or (
            isinstance(env, dict) and any(value is None for value in env.values())
        ):
            raise ValueError("Compose cannot import host environment variables")
        build = service.get("build", {})
        if isinstance(build, str):
            build = {"context": build}
        if not isinstance(build, dict) or set(build) - BUILD_KEYS:
            raise ValueError("Compose builds must stay inside the task directory")
        context = build.get("context", ".")
        dockerfile = build.get("dockerfile", "Dockerfile")
        if not isinstance(context, str) or not isinstance(dockerfile, str) or ":" in context or (
            not contained_path(path.parent, context) or not contained_path(path.parent, str(Path(context) / dockerfile))
        ):
            raise ValueError("Compose builds must stay inside the task directory")
        args = build.get("args", {})
        if (isinstance(args, list) and any(not isinstance(item, str) or "=" not in item for item in args)) or (
            isinstance(args, dict) and any(value is None for value in args.values())
        ):
            raise ValueError("Compose cannot import host build arguments")
        if "deploy" in service:
            raise ValueError("Compose deployment configuration is unavailable in Confuse")


def validate_task_files(path, name):
    for item in path.rglob("*"):
        if item.name == ".env":
            raise ValueError(f"{name} includes a .env file")
        if item.name in COMPOSE_FILES:
            validate_compose(item)


def validate_task(path, name):
    from harbor.models.task.task import Task

    if not Task.is_valid_dir(path):
        raise ValueError(f"{name} is missing required Harbor task files")
    raw = (path / "task.toml").read_bytes()
    if len(raw) > 131_072:
        raise ValueError("The Harbor task manifest is too large")
    config = tomllib.loads(raw.decode())
    environment = config.get("environment", {})
    verifier = config.get("verifier", {})
    steps = config.get("steps") or []
    phases = [config.get("agent", {}), verifier, environment, config.get("solution", {})]
    if verifier.get("environment"):
        phases.append(verifier["environment"])
    for step in steps:
        phases.extend((step.get("agent", {}), step.get("verifier", {})))
        if step.get("verifier", {}).get("environment"):
            phases.append(step["verifier"]["environment"])
    for phase in phases:
        if phase.get("mcp_servers") or phase.get("import_path") or phase.get("mounts"):
            raise ValueError(f"{name} requires a host-side extension or mount")
        if any(not isinstance(value, str) or "${" in value for value in phase.get("env", {}).values()):
            raise ValueError(f"{name} requests environment variables from the host")
        if phase.get("skills_dir") and not contained_path(path, phase["skills_dir"]):
            raise ValueError(f"{name} uses a skill path outside its task")
    validate_task_files(path, name)
    from harbor.models.task.config import TaskConfig as TaskDefinition
    task = TaskDefinition.model_validate(config)
    env = task.environment
    compose = any((path / "environment" / filename).exists() for filename in COMPOSE_FILES)
    separate = verifier.get("environment_mode") == "separate" or bool(verifier.get("environment"))
    network = env.network_mode.value
    agent_timeout = task.agent.timeout_sec
    compatible = (
        not (compose or separate or steps or env.gpus or env.tpu)
        and env.os.value == "linux"
        and network == "public"
        and agent_timeout is not None
        and agent_timeout + task.verifier.timeout_sec <= 3000
        and not env.allowed_hosts
        and all(p.get("network_mode", network) == network and not p.get("allowed_hosts") for p in phases)
    )
    image = env.docker_image or ""
    return {"name": name, "environment": snapshot(path / "environment") if (path / "environment").is_dir()
            else hashlib.sha256(image.encode()).hexdigest(),
            "image": image or None, "digest": image.split("@", 1)[1] if "@sha256:" in image else None,
            "network": network, "cpus": env.cpus, "memoryMb": env.memory_mb, "storageMb": env.storage_mb,
            "domestic": compatible}


def public_manifest(manifest):
    return {key: manifest[key] for key in ("label", "revision", "kind")} | {
        "tasks": [item["name"] for item in manifest["tasks"]]
    }


async def prepare(data, root, bundled_smoke):
    from harbor.models.job.config import DatasetConfig
    from harbor.models.task.id import GitTaskId, LocalTaskId, PackageTaskId
    from harbor.models.task.task import Task

    kind = data["kind"]
    if kind == "registry":
        dataset = data["dataset"]
        match = DATASET.fullmatch(dataset)
        if not match or len(dataset) > 160:
            raise ValueError("Use a public Harbor dataset name, optionally with @version")
        config = DatasetConfig(name=match["name"], version=match["ref"])
        tasks = []
        for item in await config.get_task_configs():
            task_id = item.get_task_id()
            if isinstance(task_id, LocalTaskId):
                raise ValueError("The registry entry refers to a local path")
            if isinstance(task_id, GitTaskId):
                url = urlsplit(task_id.git_url)
                if url.scheme != "https" or url.username or url.password or not url.hostname or not (
                    task_id.git_commit_id and re.fullmatch("[a-f0-9]{40}", task_id.git_commit_id)
                ):
                    raise ValueError("The registry entry must provide a public HTTPS repository and commit")
                if not contained_path(root, str(task_id.path)):
                    raise ValueError("Invalid registry task path")
            name = task_id.name if isinstance(task_id, PackageTaskId) else task_id.get_name()
            if not portable(name):
                raise ValueError("Invalid registry task name")
            tasks.append({"name": name, "config": item.model_dump(mode="json")})
        revision = config.ref or config.version
        label = dataset
    else:
        folder = bundled_smoke if kind == "smoke" else Path(data["path"]).resolve(strict=True)
        children = [folder] if Task.is_valid_dir(folder) else sorted(folder.iterdir())
        tasks = [{"name": child.name, "path": str(child)} for child in children
                 if portable(child.name) and not child.is_symlink() and Task.is_valid_dir(child)]
        revision = "1" if kind == "smoke" else None
        label = folder.name
    if not tasks or len(tasks) > 20_000 or len({item["name"] for item in tasks}) != len(tasks):
        raise ValueError("Choose a Harbor task or dataset with unique task names")
    result = {"label": label, "kind": kind, "revision": revision, "tasks": tasks}
    write_json(root / "source.json", result)
    return public_manifest(result)


async def materialize(preview, source, selected):
    from harbor.models.task.id import PackageTaskId
    from harbor.models.trial.config import TaskConfig
    from harbor.tasks.client import TaskClient
    from task_archive import open_task_package

    manifest = json.loads((source / "source.json").read_text())
    by_name = {item["name"]: item for item in manifest["tasks"]}
    if not all(name in by_name for name in selected):
        raise ValueError("A task is missing from the selected source")
    cache = preview / "download"
    tasks = preview / "tasks"
    tasks.mkdir()
    records = []
    client = TaskClient()
    for name in selected:
        item = by_name[name]
        target = tasks / name
        if "path" in item:
            checksum = snapshot(Path(item["path"]), target)
        else:
            task_id = TaskConfig.model_validate(item["config"]).get_task_id()
            if isinstance(task_id, PackageTaskId):
                async with open_task_package(task_id, preview, byte_limit=MAX_BYTES, entry_limit=MAX_FILES) as path:
                    checksum = snapshot(path, target)
            else:
                batch = await client.download_tasks([task_id], output_dir=cache, export=False)
                checksum = snapshot(batch.paths[0], target)
        record = validate_task(target, name)
        record["checksum"] = checksum
        binding = {key: value for key, value in record.items() if key not in {"name", "checksum"}}
        record["fingerprint"] = hashlib.sha256(json.dumps(binding, sort_keys=True).encode()).hexdigest()
        records.append(record)
    if cache.exists():
        shutil.rmtree(cache)
    result = {"label": manifest["label"], "revision": manifest["revision"], "kind": manifest["kind"],
              "checksumVersion": CHECKSUM_VERSION, "tasks": records}
    write_json(preview / "manifest.json", result)
    return result
