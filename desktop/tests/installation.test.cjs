const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const path = require("node:path");
const os = require("node:os");
const { appBundleId, productName } = require("../package.json");
const { resolveDataDirectory, removeInstallation } = require("../installation.cjs");

test("default paths preserve an existing local build and isolate earlier Confuse data", async t => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "confuse-data-path-test-"));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const current = path.join(root, appBundleId);
  const previous = path.join(root, "Confuse-Zero");
  const override = path.join(root, "explicit");
  await fs.mkdir(path.join(root, "Confuse"));
  assert.equal(resolveDataDirectory(root), current);
  await fs.mkdir(previous);
  assert.equal(resolveDataDirectory(root), previous);
  assert.equal(resolveDataDirectory(root, override), override);
  await fs.mkdir(current);
  assert.equal(resolveDataDirectory(root), current);
});

async function writeBundle(bundle, identifier) {
  const contents = path.join(bundle, "Contents");
  await fs.mkdir(contents, { recursive: true });
  await fs.writeFile(path.join(contents, "Info.plist"), [
    '<?xml version="1.0" encoding="UTF-8"?>',
    '<plist version="1.0"><dict>',
    "<key>CFBundleIdentifier</key>",
    "<string>" + identifier + "</string>",
    "</dict></plist>",
  ].join("\n"));
}

test("uninstall removes its own files and protects the earlier same-name app", async t => {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "confuse-uninstall-test-"));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const own = path.join(root, "Confuse-Zero");
  const agent = path.join(root, "Pi");
  const legacy = path.join(root, "Confuse");
  const bundle = path.join(root, productName + ".app");
  const legacyBundle = path.join(root, "older", productName + ".app");
  for (const directory of [own, agent, legacy]) await fs.mkdir(directory);
  await writeBundle(bundle, appBundleId);
  await writeBundle(legacyBundle, "com.confuse.desktop");
  await fs.mkdir(path.join(own, "Desktop"));
  await fs.writeFile(path.join(own, "confuse.sqlite"), "fixture");
  await fs.writeFile(path.join(own, "Desktop", "settings"), "fixture");
  await fs.writeFile(path.join(agent, "settings.json"), '{"name":"fixture"}');
  await fs.writeFile(path.join(legacy, "confuse.sqlite"), "old");

  await assert.rejects(removeInstallation({
    bundle: legacyBundle, data: legacy, trash: () => assert.fail("Earlier bundle must be retained"),
  }), /could not be verified/);
  await removeInstallation({
    bundle, data: resolveDataDirectory(root), trash: source => fs.rename(source, path.join(root, "Trashed.app")),
  });
  await assert.rejects(fs.access(bundle), { code: "ENOENT" });
  await assert.rejects(fs.access(own), { code: "ENOENT" });
  await fs.access(legacyBundle);
  assert.equal(await fs.readFile(path.join(agent, "settings.json"), "utf8"), '{"name":"fixture"}');
  assert.equal(await fs.readFile(path.join(legacy, "confuse.sqlite"), "utf8"), "old");
});
