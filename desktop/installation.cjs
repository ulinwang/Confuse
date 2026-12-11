const { spawnSync } = require("node:child_process");
const { existsSync } = require("node:fs");
const { rm, rmdir } = require("node:fs/promises");
const path = require("node:path");
const { appBundleId, productName } = require("./package.json");

function resolveDataDirectory(appData, override) {
  if (override) return path.resolve(override);
  const current = path.join(appData, appBundleId);
  const previous = path.join(appData, "Confuse-Zero");
  // The container-based app used the unqualified Confuse directory.
  return !existsSync(current) && existsSync(previous) ? previous : current;
}

function verifyBundle(bundle) {
  if (path.isAbsolute(bundle) && path.basename(bundle) === productName + ".app") {
    const plist = path.join(bundle, "Contents", "Info.plist");
    const result = spawnSync("/usr/bin/plutil", ["-extract", "CFBundleIdentifier", "raw", "-o", "-", plist], {
      encoding: "utf8",
      timeout: 5_000,
    });
    if (result.status === 0 && result.stdout.trim() === appBundleId) return;
  }
  throw new Error("Confuse installation path could not be verified");
}

async function removeInstallation({ bundle, data, trash }) {
  verifyBundle(bundle);
  for (const filename of ["confuse.sqlite", "confuse.sqlite-shm", "confuse.sqlite-wal", "Desktop", "Harbor"]) {
    await rm(path.join(data, filename), { recursive: ["Desktop", "Harbor"].includes(filename), force: true });
  }
  await rmdir(data).catch(error => {
    if (!["ENOTEMPTY","ENOENT"].includes(error.code)) throw error;
  });
  await trash(bundle);
}

module.exports = { resolveDataDirectory, verifyBundle, removeInstallation };
