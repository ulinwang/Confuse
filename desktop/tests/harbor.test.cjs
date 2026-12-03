const assert = require("node:assert/strict");
const { createHash } = require("node:crypto");
const { existsSync, readFileSync } = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { Backend } = require("../backend.cjs");
const { backend, shell } = require("../channels.cjs");
const { workspacePaths } = require("../next/paths.cjs");
const chinese = require("../next/overlay/src/confuse/messages.zh-CN.json");

const web = path.join(__dirname, "../next/.workspace/web");
const manifestFile = path.join(web, "confuse-upstream.json");
const expected = [
  "/project/local/harbor",
  "/project/local/harbor/new",
  "/project/local/harbor/settings",
  "/project/local/harbor/a-run",
  "/project/local/harbor/a-run/trials/a-trial",
];

test("Harbor grants only the owned list, setup, run and trial routes", async () => {
  const { harborPages } = await import("../next/source.mjs");
  const paths = workspacePaths({
    entries: {},
    desktopEntries: Object.fromEntries(harborPages.map(file => [file, true])),
    publicAssets: [],
  }, "review");
  assert.equal(harborPages.length, expected.length);
  for (const page of expected) {
    assert(paths.page(page));
    assert(paths.render("/_next/data/review" + page + ".json"));
  }
  assert(!paths.page("/project/local/harbor/a-run/trials"));
  assert(!paths.page("/project/local/harbor/a-run/trials/a%2Fb"));
  assert(!paths.page("/project/local/harbor/a-run/trials/%2E%2E"));
  assert(!paths.page("/project/local/harbor/a-run/private.log"));
});

test("Harbor file preparation and exports are mediated by native dialogs", () => {
  assert(shell.has("desktop.harbor-pick-source"));
  assert(shell.has("desktop.harbor-export"));
  assert(!backend.has("harbor.prepare-local"));
  assert(!backend.has("harbor.export"));
  for (const channel of ["settings", "preview", "discard-preview", "start", "cancel", "rerun", "artifact", "test-profile"]) {
    assert(backend.has("harbor." + channel), "missing Harbor bridge action " + channel);
  }
});

test("Harbor launch and cleanup keep waiting for the backend result", async () => {
  let written;
  const bridge = Object.assign(Object.create(Backend.prototype), {
    ready: Promise.resolve(), nextId: 0, pending: new Map(),
    child: { exitCode: null, stdin: { writable: true, write(line, callback) {
      written = JSON.parse(line);
      callback();
    } } },
  });
  for (const channel of ["harbor.start", "harbor.rerun", "harbor.retry-cleanup"]) {
    const sentAt = Date.now();
    const awaiting = bridge.request(channel, { project: "local" });
    await Promise.resolve();
    assert.equal(written.channel, channel);
    if (channel === "harbor.retry-cleanup") assert.equal(written.launchDeadlineMs, undefined);
    else assert(written.launchDeadlineMs >= sentAt + 35_000);
    assert.equal(bridge.pending.get(written.id).timer, undefined);
    bridge.receive(JSON.stringify({ id: written.id, result: { id: "accepted-run" } }));
    assert.deepEqual(await awaiting, { id: "accepted-run" });
  }
});

test("Harbor launch and cloud settings strings have Chinese translations", () => {
  for (const key of [
    "New Harbor run", "Run in Harbor", "Review and start", "Trial progress", "Sandbox settings",
    "Alibaba Cloud Agent Sandbox", "Tencent Cloud Agent Sandbox", "Volcengine AgentKit",
    "Credentials verified", "Sandbox tool name", "Prebuilt template binding", "Environment fingerprint",
    "Allow {agent} to use this model API key inside the sandbox for this run.", "Export trial CSV",
    "Harbor start timed out before the run was accepted. Try again.",
    "Harbor could not read the sealed trial results",
    "Clean up with replacement credentials", "Sandboxes awaiting cleanup",
    "Sandbox profile removed. Its Keychain entry is pending cleanup.",
    "Confuse discarded raw output because the run’s original credentials could no longer be verified.",
  ]) assert(chinese[key] && chinese[key] !== key, key);
});

test("staged Harbor pages are hashed and share the evaluation sidebar", { skip: !existsSync(manifestFile) }, async () => {
  const { harborPages } = await import("../next/source.mjs");
  const manifest = JSON.parse(readFileSync(manifestFile, "utf8"));
  for (const route of harborPages) {
    const page = readFileSync(path.join(web, "src/pages", route));
    assert.match(page.toString(), /from "@\/src\/features\/harbor\//);
    assert.equal(manifest.desktopEntries[route], createHash("sha256").update(page).digest("hex"));
  }
  const navigation = readFileSync(path.join(web, "src/components/layouts/routes.tsx"), "utf8");
  assert.match(navigation, /title: "Benchmark Discovery"[\s\S]+?title: "Harbor"[\s\S]+?group: RouteGroup\.Evaluation/);
});
