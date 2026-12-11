const assert = require("node:assert/strict");
const { createHash } = require("node:crypto");
const { existsSync, readFileSync } = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { backend } = require("../channels.cjs");
const { workspacePaths } = require("../next/paths.cjs");
const chinese = require("../next/overlay/src/confuse/messages.zh-CN.json");

test("Recap registers a project route and an explicit desktop operation set", async () => {
  const { recapPages } = await import("../next/source.mjs");
  assert.deepEqual(recapPages, ["project/[projectId]/recap.tsx"]);
  const paths = workspacePaths({
    entries: { "project/[projectId]/index.tsx": "upstream" },
    desktopEntries: Object.fromEntries(recapPages.map((route) => [route, "overlay"])),
    publicAssets: [],
  }, "recap-test");
  assert(paths.page("/project/another-project/recap"));
  assert(paths.render("/_next/data/recap-test/project/another-project/recap.json"));
  assert.equal(paths.page("/project/another-project/recap/extra"), false);
  assert.deepEqual([...backend].filter((name) => name.startsWith("recap.")).sort(), [
    "recap.configure", "recap.decide", "recap.list", "recap.run", "recap.state",
  ]);
});

test("Recap and its card actions have Simplified Chinese labels", () => {
  assert.equal(chinese.Recap, "回顾");
  assert.equal(chinese["Task Set"], "任务集");
  assert.equal(chinese["Frequent Prompt"], "常用提示词");
  assert.equal(chinese.Advice, "建议");
  assert.equal(chinese["Show patterns"], "查看错误模式");
  assert.equal(chinese["Open Recap"], "打开回顾");
  assert.equal(chinese["Saved Prompt version was deleted."], "原提示词版本已删除。");
});

test("Recap distinguishes the active connection from a saved model change", () => {
  assert.equal(chinese["Current run uses {connection} · {model}"], "本次回顾使用 {connection} · {model}");
  assert.equal(chinese["Saved model changes take effect on the next recap."], "保存的模型设置将在下一次回顾时生效。");
});

test("background runs keep the Recap pages and the identity of the current card", () => {
  const page = readFileSync(path.join(__dirname, "../next/overlay/src/features/recap/RecapPage.tsx"), "utf8");
  assert.match(page, /queryKey: \["recap-cards", project, view\]/);
  assert.match(page, /cards\.findIndex\(\(card\) => card\.id === /);
});

test("a draft revision preserves the mounted review card", () => {
  const page = readFileSync(path.join(__dirname, "../next/overlay/src/features/recap/RecapPage.tsx"), "utf8");
  assert.equal(page.includes("<ReviewCard key={current.id}"), true);
});

const staged = path.join(__dirname, "../next/.workspace/web");
const manifestPath = path.join(staged, "confuse-upstream.json");
test("the staged workspace serves Recap from its desktop overlay", { skip: !existsSync(manifestPath) }, async () => {
  const { recapPages } = await import("../next/source.mjs");
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  for (const route of recapPages) {
    const page = readFileSync(path.join(staged, "src/pages", route));
    assert.equal(manifest.desktopEntries[route], createHash("sha256").update(page).digest("hex"));
    assert.match(page.toString(), /features\/recap\/RecapPage/);
  }
  const routes = readFileSync(path.join(staged, "src/components/layouts/routes.tsx"), "utf8");
  assert.match(routes, /title: "Recap",[\s\S]*?group: RouteGroup\.Observability/);
  const head = readFileSync(path.join(staged, "src/components/layouts/default-head/DefaultHead.tsx"), "utf8");
  assert.match(head, /"\/project\/\[projectId\]\/recap".*includes\(pathname\).*<title>/);
});
