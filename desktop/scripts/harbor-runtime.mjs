import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { cpSync, existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const desktop = path.resolve(fileURLToPath(new URL("..", import.meta.url)));
const source = path.join(desktop, "harbor");
const build = path.join(desktop, "build");
const asset = "cpython-3.12.16%2B20261124-aarch64-apple-darwin-install_only_stripped.tar.gz";
const archiveSha = "9d6d9d0d85feda3f9cb4eb3e048f0fed21ed280feda087927eaa4fbc7124826f";
const files = ["runner.py", "sources.py", "task_archive.py", "docker_env.py", "domestic.py", "domestic_worker.py", "owned.py", "LICENSE", "NOTICE.md", "runtime.lock", "compat.lock"];
const digest = file => createHash("sha256").update(readFileSync(file)).digest("hex");

export function prepareHarborRuntime() {
  if (process.platform !== "darwin" || process.arch !== "arm64") throw new Error("The Confuse Harbor runtime targets macOS arm64");
  mkdirSync(build, { recursive: true });
  const output = path.join(build, "harbor-runtime");
  const temporary = path.join(build, "harbor-runtime.staging");
  const key = [archiveSha, ...["runtime.lock", "compat.lock"].map(name => digest(path.join(source, name)))].join("\n");
  if (!existsSync(path.join(output, ".runtime-key")) || readFileSync(path.join(output, ".runtime-key"), "utf8") !== key) {
    const archive = process.env.CONFUSE_HARBOR_PYTHON_ARCHIVE || path.join(build, "harbor-python.tar.gz");
    if (!existsSync(archive) || digest(archive) !== archiveSha) {
      if (process.env.CONFUSE_HARBOR_PYTHON_ARCHIVE) throw new Error("The provided Python archive does not match the pinned SHA-256");
      const download = archive + ".part";
      execFileSync("curl", ["--fail", "--location", "--retry", "2", "--continue-at", "-", "--output", download,
        "https://github.com/astral-sh/python-build-standalone/releases/download/20261124/" + asset], { stdio: "inherit" });
      if (digest(download) !== archiveSha) throw new Error("Bundled Python archive failed its SHA-256 check");
      renameSync(download, archive);
    }
    rmSync(temporary, { recursive: true, force: true });
    mkdirSync(temporary, { recursive: true });
    execFileSync("tar", ["-xzf", archive, "-C", temporary], { stdio: "inherit" });
    const python = path.join(temporary, "python", "bin", "python3");
    for (const [lock, destination] of [["runtime.lock", "packages"], ["compat.lock", "compat"]]) {
      execFileSync(process.env.CONFUSE_HARBOR_UV || "uv", ["pip", "sync", "--python", python,
        "--target", path.join(temporary, destination), "--index-url", "https://pypi.org/simple",
        "--require-hashes", "--only-binary", ":all:", path.join(source, lock)], { stdio: "inherit" });
    }
    const license = path.join(temporary, "python", "lib", "python3.12", "LICENSE.txt");
    cpSync(license, path.join(temporary, "PYTHON-LICENSE.txt"));
    writeFileSync(path.join(temporary, ".runtime-key"), key);
    rmSync(output, { recursive: true, force: true });
    renameSync(temporary, output);
  }
  for (const file of files) cpSync(path.join(source, file), path.join(output, file));
  const smoke = path.join(output, "smoke");
  rmSync(smoke, { recursive: true, force: true });
  cpSync(path.join(source, "smoke"), smoke, { recursive: true });
  execFileSync(path.join(output, "python", "bin", "python3"), ["-I", path.join(output, "runner.py"), "version"], { stdio: "inherit" });
  return output;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) prepareHarborRuntime();
