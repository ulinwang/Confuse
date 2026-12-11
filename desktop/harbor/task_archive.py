"""Download and unpack a public Harbor task within the preview's disk budget."""
from contextlib import asynccontextmanager
import gzip
import os
from pathlib import Path, PurePosixPath
import tarfile
import tempfile
from urllib.parse import urlsplit
from uuid import uuid4

ARCHIVE_LIMIT = "The Harbor task package exceeds Confuse's archive limits"
INVALID_ENTRY = "The Harbor task package contains an invalid archive entry"
TRANSFER_ERROR = "Could not download the public Harbor task package"
METADATA_LIMIT = 1024 * 1024
METADATA_TYPES = {
    tarfile.XHDTYPE, tarfile.XGLTYPE, tarfile.SOLARIS_XHDTYPE,
    tarfile.GNUTYPE_LONGNAME, tarfile.GNUTYPE_LONGLINK,
}


def archive_budget(byte_limit, entry_limit):
    # Allow space for headers, padding, and gzip overhead in addition to file contents.
    return byte_limit + (entry_limit + 1) * 4096 + METADATA_LIMIT


class BoundedTarHeader(tarfile.TarInfo):
    @classmethod
    def frombuf(cls, buf, encoding, errors):
        member = super().frombuf(buf, encoding, errors)
        # tarfile reads PAX and GNU extension records before yielding the entry.
        if member.type in METADATA_TYPES and member.size > METADATA_LIMIT:
            raise ValueError(ARCHIVE_LIMIT)
        return member


class BoundedReader:
    def __init__(self, stream, limit):
        self.stream = stream
        self.remaining = limit

    def read(self, size):
        data = self.stream.read(min(size, self.remaining + 1))
        if len(data) > self.remaining:
            raise ValueError(ARCHIVE_LIMIT)
        self.remaining -= len(data)
        return data


def extract_task_archive(source, destination, *, byte_limit, entry_limit):
    destination.mkdir()
    path_limit = os.pathconf(destination, "PC_PATH_MAX")
    paths = set()
    count = total = 0
    saw_root = False

    def validate(member):
        nonlocal count, total, saw_root
        name = PurePosixPath(member.name)
        if (name.is_absolute() or ".." in name.parts or len(os.fsencode(member.name)) >= path_limit
                or not (member.isdir() or member.isreg()) or member.size < 0):
            raise ValueError(INVALID_ENTRY)
        if member.sparse is not None and any(
            offset < 0 or size < 0 or offset + size > member.size for offset, size in member.sparse
        ):
            raise ValueError(INVALID_ENTRY)
        if not name.parts:
            if saw_root or not member.isdir():
                raise ValueError(INVALID_ENTRY)
            saw_root = True
        else:
            count += 1
            total += member.size
            if count > entry_limit or total > byte_limit:
                raise ValueError(ARCHIVE_LIMIT)
            # A tar entry may create parent directories that have no header of their own.
            while name.parts and name not in paths:
                paths.add(name)
                if len(paths) > entry_limit:
                    raise ValueError(ARCHIVE_LIMIT)
                name = name.parent

    try:
        with gzip.open(source, "rb") as stream:
            bounded = BoundedReader(stream, archive_budget(byte_limit, entry_limit))
            with tarfile.open(fileobj=bounded, mode="r|", tarinfo=BoundedTarHeader) as archive:
                def checked_members():
                    for member in archive:
                        validate(member)
                        yield member

                archive.extractall(destination, members=checked_members(), filter="data")
    except (tarfile.TarError, EOFError, gzip.BadGzipFile):
        raise ValueError(INVALID_ENTRY) from None


async def download_archive(grant, destination, limit):
    import httpx

    url = urlsplit(grant.url)
    loopback = url.scheme == "http" and url.hostname in {"localhost", "127.0.0.1", "::1"}
    if (grant.protocol != "http" or grant.method != "GET" or grant.archive_member is not None
            or not url.hostname or (url.scheme != "https" and not loopback)
            or url.username or url.password or url.fragment):
        raise ValueError(TRANSFER_ERROR)
    expected = grant.size_bytes
    if expected is not None and not (isinstance(expected, (int, float)) and 0 <= expected <= limit):
        raise ValueError(ARCHIVE_LIMIT)
    # The signed transfer uses a separate client and never receives the Harbor API token.
    request = httpx.Request("GET", grant.url, headers=grant.headers)
    count = 0
    try:
        async with httpx.AsyncClient(timeout=60, follow_redirects=False) as client:
            response = await client.send(request, auth=None, stream=True)
            try:
                response.raise_for_status()
                with destination.open("xb") as output:
                    async for chunk in response.aiter_raw(chunk_size=1024 * 1024):
                        count += len(chunk)
                        if count > limit:
                            raise ValueError(ARCHIVE_LIMIT)
                        if expected is not None and count > expected:
                            raise ValueError(TRANSFER_ERROR)
                        output.write(chunk)
            finally:
                await response.aclose()
    except httpx.HTTPError:
        raise ValueError(TRANSFER_ERROR) from None
    if expected is not None and count != expected:
        raise ValueError(TRANSFER_ERROR)


@asynccontextmanager
async def open_task_package(task, preview, *, byte_limit, entry_limit):
    from harbor.api.packages import task_version
    from harbor.storage.package_downloads import package_download_session

    with tempfile.TemporaryDirectory(dir=preview) as temporary:
        root = Path(temporary)
        archive = root / "task.tar.gz"
        async with package_download_session() as client:
            version = await task_version(client, organization=task.org, name=task.name, ref=task.ref or "latest")
            if version is None:
                raise ValueError("The public Harbor task package version was not found")
            grant = await client.packages.download_archive(version_id=version.id, transfer_id=str(uuid4()))
            await download_archive(grant, archive, archive_budget(byte_limit, entry_limit))
        task_root = root / "task"
        extract_task_archive(archive, task_root, byte_limit=byte_limit, entry_limit=entry_limit)
        archive.unlink()
        yield task_root
