const assert = require("node:assert/strict");
const { mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const path = require("node:path");
const test = require("node:test");

const messages = "../next/overlay/src/confuse/i18n/messages.mjs";
const localization = "../next/localization";

test("domain lookup falls back to common and exact English without leaking domains", async () => {
  const { translateMessage } = await import(messages);
  assert.equal(translateMessage("zh-CN", "Home", { domain: "home", collectMissing: false }), "首页");
  assert.equal(translateMessage("zh-CN", "Traces", { domain: "home", collectMissing: false }), "调用链");
  assert.equal(translateMessage("zh-CN", "Alerts", { domain: "home", collectMissing: false }), "Alerts");
  assert.equal(translateMessage("zh-CN", "Unreviewed English", { domain: "home", collectMissing: false }), "Unreviewed English");
  assert.equal(translateMessage("en", "Home", { domain: "home", collectMissing: false }), "Home");
  assert.equal(translateMessage("en", "Unreviewed English", { collectMissing: false }), "Unreviewed English");
});

test("named interpolation preserves zero, empty, Chinese and brace-containing values", async () => {
  const { translateMessage } = await import(messages);
  const source = "zero={zero}; empty={empty}; chinese={chinese}; braces={braces}; missing={missing}";
  assert.equal(translateMessage("en", source, {
    substitutions: { zero: 0, empty: "", chinese: "中文", braces: "{raw}" },
    collectMissing: false,
  }), "zero=0; empty=; chinese=中文; braces={raw}; missing={missing}");
});

test("English one/other and natural Chinese count messages handle 0, 1 and 2", async () => {
  const { translateMessage } = await import(messages);
  const message = {
    key: "{count} unread",
    one: "{count} unread notification",
    other: "{count} unread notifications",
  };
  for (const count of [0, 1, 2]) {
    const english = count === 1 ? "1 unread notification" : `${count} unread notifications`;
    assert.equal(translateMessage("en", message, { domain: "shell", substitutions: { count } }), english);
    assert.equal(translateMessage("zh-CN", message, { domain: "shell", substitutions: { count } }), `${count} 条未读`);
  }
});

test("rich-text parts preserve structured links, raw values and untranslated placeholders", async () => {
  const { formatRichMessage, translateRichMessage } = await import(messages);
  const link = { href: "https://example.test/docs", label: "文档" };
  const parts = translateRichMessage("en", "Read {link}; keep {raw}; unresolved {missing}", {
    domain: "common",
    substitutions: { link, raw: "{metadata.key}" },
    collectMissing: false,
  });
  assert.deepEqual(parts, ["Read ", link, "; keep ", "{metadata.key}", "; unresolved ", "{missing}"]);
  assert.equal(parts[1], link);
  assert.equal(parts[1].href, "https://example.test/docs");
  assert.deepEqual(formatRichMessage("{count} 条未读", { count: 0 }), [0, " 条未读"]);
});

test("enum translation is finite and unknown raw values remain source-identical", async () => {
  const { translateEnumLabel } = await import(messages);
  const labels = { HOME: "Home" };
  assert.equal(translateEnumLabel("zh-CN", "home", "HOME", labels, { collectMissing: false }), "首页");
  assert.equal(translateEnumLabel("en", "home", "HOME", labels, { collectMissing: false }), "Home");
  assert.equal(translateEnumLabel("zh-CN", "home", "RAW_SERVER_ENUM", labels, { collectMissing: false }), "RAW_SERVER_ENUM");
});

test("number, date and relative-time helpers use the selected locale", async () => {
  const { formatLocaleDate, formatLocaleNumber, formatLocaleRelativeTime } = await import(messages);
  assert.equal(formatLocaleNumber("en", 12345.6), "12,345.6");
  assert.equal(formatLocaleNumber("zh-CN", 12345.6), "12,345.6");
  const date = new Date("2026-01-02T03:04:05.000Z");
  assert(formatLocaleDate("zh-CN", date, { timeZone: "UTC", year: "numeric", month: "2-digit" }).includes("2026"));
  assert(formatLocaleDate("en", date, { timeZone: "UTC", year: "numeric", month: "2-digit" }).includes("2026"));
  assert(formatLocaleRelativeTime("zh-CN", "2026-01-02T01:04:05.000Z", { now: date }).includes("小时"));
});

test("development and test missing-key collection is observable and clearable", async () => {
  const { clearMissingKeys, getMissingKeys, translateMessage } = await import(messages);
  clearMissingKeys();
  assert.equal(translateMessage("zh-CN", "Missing test key", { domain: "skills", collectMissing: true }), "Missing test key");
  assert.deepEqual(getMissingKeys(), [{ domain: "skills", key: "Missing test key" }]);
  translateMessage("en", "Another missing key", { domain: "skills", collectMissing: true });
  assert.equal(getMissingKeys().length, 1);
  clearMissingKeys();
  assert.deepEqual(getMissingKeys(), []);
});

test("all 72 routes, shared surfaces and explicit redirect destinations have one owner", async () => {
  const { localizationDomains, routeAliases, routeOwners, routeRedirects, shellSurfaces } = await import(`${localization}/manifest.mjs`);
  assert.equal(routeOwners.length, 72);
  assert.equal(new Set(routeOwners.map((owner) => owner.route)).size, 72);
  assert.equal(shellSurfaces.length, 2);
  const expected = {
    home: 1, "dashboards-widgets": 6, alerts: 4, observability: 8, topics: 1,
    prompts: 4, skills: 3, datasets: 9, experiments: 2, evaluators: 19,
    annotation: 4, scores: 2, playground: 1, gateway: 3, "settings-account": 5,
  };
  for (const [domain, count] of Object.entries(expected)) {
    assert.equal(routeOwners.filter((owner) => owner.owner === domain).length, count, domain);
  }
  assert.equal(localizationDomains.length, 17);
  assert(routeRedirects.some((redirect) => redirect.route.endsWith("models.tsx") && redirect.destination.includes("settings/models")));
  assert(routeRedirects.filter((redirect) => redirect.route.includes("evals/configs")).length === 3);
  assert(routeAliases.every((alias) => alias.destination));
});

test("catalog migration preserves every legacy entry exactly once", async () => {
  const { catalogs } = await import("../next/overlay/src/confuse/i18n/catalog.mjs");
  const legacy = JSON.parse(readFileSync(path.join(__dirname, "../next/overlay/src/confuse/messages.zh-CN.json"), "utf8"));
  assert.equal(Object.keys(legacy).length, 148);
  const owners = new Map();
  for (const [domain, catalog] of Object.entries(catalogs)) {
    for (const [key, translation] of Object.entries(catalog)) {
      if (!owners.has(key)) owners.set(key, []);
      owners.get(key).push({ domain, translation });
    }
  }
  for (const [key, translation] of Object.entries(legacy)) {
    assert.equal(owners.get(key)?.length, 1, key);
    assert.equal(owners.get(key)[0].translation, translation, key);
  }
  assert.equal([...owners.values()].reduce((sum, entries) => sum + entries.length, 0), 151);
});

test("duplicate JSON keys and placeholder sets are machine-checkable", async () => {
  const { parseJsonWithDuplicates, placeholders } = await import(`${localization}/audit.mjs`);
  const parsed = parseJsonWithDuplicates('{"one":"一","one":"重复","nested":{"two":2},"array":[true,null]}');
  assert.deepEqual(parsed.duplicates, ["one"]);
  assert.equal(parsed.value.nested.two, 2);
  assert.deepEqual(placeholders("{count} items for {name}"), ["count", "name"]);
  assert.notDeepEqual(placeholders("{count} items"), placeholders("{count} 项，属于 {name}"));
});

test("glossary contains canonical concepts and source-identical content rules", async () => {
  const glossary = JSON.parse(readFileSync(path.join(__dirname, "../next/localization/glossary.json"), "utf8"));
  const terms = new Map(glossary.terms.map((term) => [term.english, term.chinese]));
  const required = {
    Label: "标签", Tag: "标记", "LLM-as-a-judge": "LLM 评审",
    "Score Configs": "评分配置", "Scores Configs": "评分配置", Trace: "调用链",
    Observation: "观测记录", "Dataset Run": "数据集运行", Experiment: "实验",
    Evaluator: "评估器", Annotation: "标注", Dashboard: "仪表盘", Widget: "小组件",
    Playground: "调试台", Token: "Token", Cost: "费用", Spend: "支出", Latency: "延迟",
  };
  for (const [english, chinese] of Object.entries(required)) assert.equal(terms.get(english), chinese, english);
  assert(glossary.sourceIdentical.technicalValues.length > 10);
  assert(glossary.sourceIdentical.managedTemplateContent.length >= 4);
});

test("baseline audit passes while require-complete rejects pending domains", async () => {
  const { auditLocalization } = await import(`${localization}/audit.mjs`);
  const baseline = auditLocalization();
  assert.equal(baseline.ok, true, baseline.errors.join("\n"));
  assert.equal(baseline.catalogKeyCount, 151);
  assert.equal(baseline.legacyKeyCount, 148);
  assert.equal(baseline.pendingDomains.length, 17);
  assert.equal(baseline.dynamicKeys.length, 3);
  assert(baseline.resolvedDynamicKeys.length >= 9);
  const strict = auditLocalization({ requireComplete: true });
  assert.equal(strict.ok, false);
  assert(strict.errors.some((error) => error.startsWith("Pending localization coverage:")));
});

test("staged-source replacement is exact-once and target constrained", async () => {
  const { createAdapterContext, matchesTarget } = await import(`${localization}/adapt.mjs`);
  const directory = mkdtempSync(path.join(tmpdir(), "confuse-i18n-adapt-"));
  try {
    const file = path.join(directory, "feature/page.tsx");
    require("node:fs").mkdirSync(path.dirname(file), { recursive: true });
    writeFileSync(file, 'const title = "Home";\n');
    const context = createAdapterContext({ src: directory, domain: "home", targets: ["feature/**"] });
    context.replace("feature/page.tsx", 'const title = "Home";', 'const title = t("Home");');
    assert.equal(readFileSync(file, "utf8"), 'const title = t("Home");\n');
    assert.throws(() => context.replace("feature/page.tsx", 'const title = "Home";', 'const title = "Again";'), /did not match once/);
    assert.throws(() => context.replace("other/page.tsx", "x", "y"), /outside its registry ownership/);
    assert.equal(matchesTarget("feature/page.tsx", ["feature/**"]), true);
    assert.equal(matchesTarget("feature-other/page.tsx", ["feature/**"]), false);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
