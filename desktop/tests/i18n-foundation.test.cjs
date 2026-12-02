const assert = require("node:assert/strict");
const { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const path = require("node:path");
const test = require("node:test");

const messages = "../next/overlay/src/confuse/i18n/messages.mjs";
const localization = "../next/localization";
const reportedCommonMessage = 'Adds a placeholder to inject message pairs, e.g. a message history (with "...")';
const reportedSettingsMessage = "This project receives the organization's AI Gateway traces. Only members who can manage the AI Gateway can delete it.";
const domainQuotedMessages = [
  "An evaluator's target data may only be configured at creation.",
  "Couldn't generate an evaluator description",
  "This evaluator won't be able to run until a model is configured. Do you want to create it anyway?",
  'Selected observations will be added to queue "{queueName}". This may take a minute.',
  "Provider name cannot contain colons. Use a format like 'OpenRouter_Mistral' instead.",
  'Please confirm with "{confirmation}"',
  "The model '{modelName}' has been successfully updated. New generations will use these model prices.",
  "Use slashes '/' in dataset names to organize them into folders.",
  "You don't have permission to duplicate this dataset.",
  'When a single csv column is mapped to a dataset item field, wrap its value in an object instead of using the raw value. Example: {"columnName": "value"} instead of "value"',
  "This map's first topics are still being built.",
  "Recluster this map's topics now instead of waiting for the nightly update.",
  'Enable "*" for all models. Claude can\'t use this connection and won\'t ask for confirmation.',
  "You don't have permission to manage evaluators",
  "Describe the tool's purpose and usage",
  "This description will be sent to the LLM to help it understand the tool's purpose and functionality.",
  "Prompts from the playground can only be saved to 'chat' prompts as they include multiple system/user messages.",
  "Cohen's κ",
  'Example: If one trace has 2 "gpt4" scores and 3 "gemini" scores, this creates 6 matched pairs (2 × 3 = 6).',
  'Ask Halo "{query}"',
  "The copy is now this project's Home dashboard",
];

function createLocalizationFixture() {
  const directory = mkdtempSync(path.join(tmpdir(), "confuse-i18n-foundation-"));
  const source = path.join(__dirname, "../next");
  for (const relative of ["localization/glossary.json", "localization/legacy-owners.json", "localization/adapters", "overlay/src/confuse/i18n/catalogs", "overlay/src/confuse/messages.zh-CN.json", "overlay/src/confuse/DesktopControls.tsx", "overlay/src/confuse/Unavailable.tsx", "overlay/src/confuse/local-deployment.ts", "overlay/src/features/benchmarks"]) {
    cpSync(path.join(source, relative), path.join(directory, relative), { recursive: true });
  }
  return directory;
}

function updateJson(file, update) {
  const value = JSON.parse(readFileSync(file, "utf8"));
  update(value);
  writeFileSync(file, JSON.stringify(value, null, 2) + "\n");
}

test("domain lookup falls back to common and exact English without leaking domains", async () => {
  const { translateMessage } = await import(messages);
  assert.equal(translateMessage("zh-CN", "Home", { domain: "home", collectMissing: false }), "首页");
  assert.equal(translateMessage("zh-CN", "Traces", { domain: "home", collectMissing: false }), "调用链");
  assert.equal(translateMessage("zh-CN", "Alerts", { domain: "home", collectMissing: false }), "Alerts");
  assert.equal(translateMessage("zh-CN", "Unreviewed English", { domain: "home", collectMissing: false }), "Unreviewed English");
  assert.equal(translateMessage("en", "Home", { domain: "home", collectMissing: false }), "Home");
  assert.equal(translateMessage("en", "Unreviewed English", { collectMissing: false }), "Unreviewed English");
});

test("domain overrides cannot change the legacy unscoped catalog", async () => {
  const { catalogs } = await import("../next/overlay/src/confuse/i18n/catalog.mjs");
  const { translateMessage } = await import(messages);
  const hadOverride = Object.hasOwn(catalogs.evaluators, "Disconnect");
  const previousOverride = catalogs.evaluators.Disconnect;
  catalogs.evaluators.Disconnect = "解除关联";
  try {
    assert.equal(translateMessage("zh-CN", "Disconnect", { domain: "evaluators", collectMissing: false }), "解除关联");
    assert.equal(translateMessage("zh-CN", "Disconnect", { domain: "shell", collectMissing: false }), "断开连接");
    assert.equal(translateMessage("zh-CN", "Disconnect", { collectMissing: false }), "断开连接");
    assert.equal(translateMessage("en", "Disconnect", { domain: "evaluators", collectMissing: false }), "Disconnect");
  } finally {
    if (hadOverride) catalogs.evaluators.Disconnect = previousOverride;
    else delete catalogs.evaluators.Disconnect;
  }
});

test("audit permits domain overrides while enforcing the legacy owner", async () => {
  const { auditLocalization } = await import(`${localization}/audit.mjs`);
  const directory = createLocalizationFixture();
  try {
    const evaluatorFile = path.join(directory, "overlay/src/confuse/i18n/catalogs/zh-CN/evaluators.json");
    const evaluator = JSON.parse(readFileSync(evaluatorFile, "utf8"));
    evaluator.Disconnect = "解除关联";
    writeFileSync(evaluatorFile, JSON.stringify(evaluator, null, 2) + "\n");
    const overridden = auditLocalization({ root: directory });
    assert.equal(overridden.ok, true, overridden.errors.join("\n"));

    const shellFile = path.join(directory, "overlay/src/confuse/i18n/catalogs/zh-CN/shell.json");
    const shell = JSON.parse(readFileSync(shellFile, "utf8"));
    delete shell.Disconnect;
    writeFileSync(shellFile, JSON.stringify(shell, null, 2) + "\n");
    const missingOwner = auditLocalization({ root: directory });
    assert.equal(missingOwner.ok, false);
    assert(missingOwner.errors.some((error) => error.includes("Legacy owner migration mismatch: shell/Disconnect")));
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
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
  const foldersLink = { href: "/folders", label: "folders" };
  assert.deepEqual(translateRichMessage("en", "Use slashes '/' in prompt names to organize them into {foldersLink}.", {
    substitutions: { foldersLink }, collectMissing: false,
  }), ["Use slashes '/' in prompt names to organize them into ", foldersLink, "."]);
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

test("all 74 routes, shared surfaces and explicit redirect destinations have one owner", async () => {
  const { localizationDomains, routeAliases, routeOwners, routeRedirects, shellSurfaces } = await import(`${localization}/manifest.mjs`);
  assert.equal(routeOwners.length, 74);
  assert.equal(new Set(routeOwners.map((owner) => owner.route)).size, 74);
  assert.equal(shellSurfaces.length, 2);
  const expected = {
    home: 1, "dashboards-widgets": 6, alerts: 4, observability: 8, topics: 1,
    prompts: 4, skills: 3, datasets: 9, benchmarks: 2, experiments: 2, evaluators: 19,
    annotation: 4, scores: 2, playground: 1, gateway: 3, "settings-account": 5,
  };
  for (const [domain, count] of Object.entries(expected)) {
    assert.equal(routeOwners.filter((owner) => owner.owner === domain).length, count, domain);
  }
  assert.equal(localizationDomains.length, 18);
  assert(routeRedirects.some((redirect) => redirect.route.endsWith("models.tsx") && redirect.destination.includes("settings/models")));
  assert(routeRedirects.filter((redirect) => redirect.route.includes("evals/configs")).length === 3);
  assert(routeAliases.every((alias) => alias.destination));
});

test("surveyed shared files have one owner and evaluator aliases are explicit", async () => {
  const { ownersForStagedFile, requiredSharedTargets } = await import(`${localization}/ownership.mjs`);
  const { routeAliases } = await import(`${localization}/manifest.mjs`);
  for (const [file, expected] of requiredSharedTargets) {
    assert.deepEqual(ownersForStagedFile(file), [expected], file);
  }
  assert.deepEqual(ownersForStagedFile("packages/shared/src/env.ts"), ["common"]);
  assert.deepEqual(ownersForStagedFile("server/auth.ts"), ["common"]);
  assert.deepEqual(ownersForStagedFile("features/monitors/components/MonitorForm.tsx"), ["alerts"]);
  for (const route of ["evals/new.tsx", "evals/[evaluatorId].tsx", "evals/rules.tsx", "evals/v2/new.tsx", "evals/v2/[evaluatorId].tsx", "evals/v2/rules.tsx"]) {
    assert(routeAliases.some((alias) => alias.route.endsWith(route) && alias.destination.includes("features/evals/v2/pages/")), route);
  }
});

test("catalog migration preserves each declared legacy owner and allows overrides", async () => {
  const { catalogs } = await import("../next/overlay/src/confuse/i18n/catalog.mjs");
  const legacy = JSON.parse(readFileSync(path.join(__dirname, "../next/overlay/src/confuse/messages.zh-CN.json"), "utf8"));
  const owners = JSON.parse(readFileSync(path.join(__dirname, "../next/localization/legacy-owners.json"), "utf8"));
  assert.equal(Object.keys(legacy).length, 149);
  for (const [domain, keys] of Object.entries(owners)) {
    for (const key of keys) assert.equal(catalogs[domain][key], legacy[key], `${domain}/${key}`);
  }
  const hadOverride = Object.hasOwn(catalogs.evaluators, "Disconnect");
  const previousOverride = catalogs.evaluators.Disconnect;
  catalogs.evaluators.Disconnect = "解除关联";
  try {
    assert.equal(catalogs.shell.Disconnect, "断开连接");
    for (const [domain, keys] of Object.entries(owners)) {
      for (const key of keys) assert.equal(catalogs[domain][key], legacy[key], `${domain}/${key}`);
    }
  } finally {
    if (hadOverride) catalogs.evaluators.Disconnect = previousOverride;
    else delete catalogs.evaluators.Disconnect;
  }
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

test("baseline audit validates migration without depending on domain progress totals", async () => {
  const { auditLocalization } = await import(`${localization}/audit.mjs`);
  const baseline = auditLocalization();
  assert.equal(baseline.ok, true, baseline.errors.join("\n"));
  assert.equal(baseline.legacyKeyCount, 149);
  assert(baseline.catalogKeyCount >= baseline.legacyKeyCount);
  assert(Array.isArray(baseline.pendingDomains));
  assert(Array.isArray(baseline.dynamicKeys));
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
    writeFileSync(file, 'const title = "Langfuse Home";\n');
    assert.throws(() => context.replace("feature/page.tsx", 'const title = "Langfuse Home";', 'const title = t("Home");'), /absent from its source/);
    assert.equal(matchesTarget("feature/page.tsx", ["feature/**"]), true);
    assert.equal(matchesTarget("feature-other/page.tsx", ["feature/**"]), false);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("adapter preserves escaped source keys and rejects truncated or invented keys", async () => {
  const { createAdapterContext } = await import(`${localization}/adapt.mjs`);
  const directory = mkdtempSync(path.join(tmpdir(), "confuse-i18n-escaped-adapt-"));
  const file = path.join(directory, "feature/page.tsx");
  const singleQuotedKey = 'It\'s "single" \\ path';
  const unicodeKey = 'Say "hello" from C:\\Temp';
  const productionLabel = 'Set the "production" label';
  const downloadPrompts = "Download this project's prompts as JSON.";
  const cases = [
    { key: reportedCommonMessage, literal: JSON.stringify(reportedCommonMessage) },
    { key: reportedSettingsMessage, literal: JSON.stringify(reportedSettingsMessage) },
    { key: singleQuotedKey, literal: String.raw`'It\'s "single" \\ path'` },
    { key: unicodeKey, literal: String.raw`"Say \u0022hello\u0022 from C:\\Temp"` },
    ...domainQuotedMessages.map((key) => ({ key, literal: JSON.stringify(key) })),
    { key: productionLabel, before: "<FormLabel>Set the &quot;production&quot; label</FormLabel>", after: `<FormLabel>{t(${JSON.stringify(productionLabel)})}</FormLabel>` },
    { key: downloadPrompts, before: "<p>Download this project&apos;s prompts as JSON.</p>", after: `<p>{t(${JSON.stringify(downloadPrompts)})}</p>` },
    { key: "You don't have permission to add one.", literal: JSON.stringify("You don't have permission to add one.") },
  ];
  try {
    mkdirSync(path.dirname(file), { recursive: true });
    const context = createAdapterContext({ src: directory, domain: "common", targets: ["feature/**"] });
    for (const [index, item] of cases.entries()) {
      const before = item.before ?? `const message${index} = ${item.literal};`;
      const after = item.after ?? `const message${index} = t(${item.literal});`;
      writeFileSync(file, before);
      context.replace("feature/page.tsx", before, after);
      assert.equal(readFileSync(file, "utf8"), after);
    }

    const descriptorKey = '{count} "quoted" organization\'s items';
    const descriptorOne = '{count} "quoted" organization\'s item';
    const richKey = "Use slashes '/' in prompt names to organize them into {foldersLink}.";
    const enumKey = 'It\'s "Ready"';
    const before = `const descriptor = { key: ${JSON.stringify(descriptorKey)}, one: ${JSON.stringify(descriptorOne)}, other: ${JSON.stringify(descriptorKey)} };\nconst rich = ${JSON.stringify(richKey)};\nconst label = ${JSON.stringify(enumKey)};`;
    const after = `t({ key: ${JSON.stringify(descriptorKey)}, one: ${JSON.stringify(descriptorOne)}, other: ${JSON.stringify(descriptorKey)} }, { count });\nrich(${JSON.stringify(richKey)}, { foldersLink });\nenumLabel("READY", { READY: ${JSON.stringify(enumKey)} });`;
    writeFileSync(file, before);
    context.replace("feature/page.tsx", before, after);
    assert.deepEqual(context.report().sourceKeys, [...cases.map((item) => item.key), descriptorKey, richKey, enumKey].sort());

    const shellSource = `const label = otherShellVariant === "classic" ? "Switch to classic navigation" : "Try the new navigation";\n      onClick: () => {`;
    const shellBoundary = "      onClick: () => {";
    const shellAdapted = '      content: t(otherShellVariant === "classic" ? "Switch to classic navigation" : "Try the new navigation"),\n      onClick: () => {';
    writeFileSync(file, shellSource);
    context.replace("feature/page.tsx", shellBoundary, shellAdapted);
    assert(context.report().sourceKeys.includes("Switch to classic navigation"));
    assert(context.report().sourceKeys.includes("Try the new navigation"));

    writeFileSync(file, 'const message = "It\'s not a prefix";');
    assert.throws(
      () => context.replace("feature/page.tsx", 'const message = "It\'s not a prefix";', 'const message = t("It");'),
      /absent from its source: It$/,
    );
    writeFileSync(file, 'const message = "Homepage";');
    assert.throws(
      () => context.replace("feature/page.tsx", 'const message = "Homepage";', 'const message = t("Home");'),
      /absent from its source: Home$/,
    );
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("audit shares escaped literal parsing and descriptor provenance with strict placeholder checks", async () => {
  const { auditLocalization } = await import(`${localization}/audit.mjs`);
  const directory = createLocalizationFixture();
  const adapter = path.join(directory, "localization/adapters/home.mjs");
  const catalogFile = path.join(directory, "overlay/src/confuse/i18n/catalogs/zh-CN/home.json");
  const originalAdapter = readFileSync(adapter, "utf8");
  const descriptorKey = '{count} "quoted" organization\'s descriptor items';
  const descriptorOne = '{count} "quoted" organization\'s descriptor item';
  const defaultOther = '{count} default "other" C:\\Temp items';
  const defaultOne = '{count} default "other" C:\\Temp item';
  const richKey = "Use slashes '/' in prompt names to organize them into {foldersLink}.";
  const enumKey = 'It\'s "Ready"';
  const backslashKey = 'It\'s "quoted" C:\\Temp\\file';
  const productionLabel = 'Set the "production" label';
  const downloadPrompts = "Download this project's prompts as JSON.";
  const permissionMessage = "You don't have permission to add one.";
  function sourcePlaceholders(key) {
    return [...new Set([...key.matchAll(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g)].map((match) => match[1]))];
  }
  function instrumentation({ callValues = "{ count }", richValues = "{ foldersLink }", one = defaultOne, comment = "" } = {}) {
    return `
const common = t(${JSON.stringify(reportedCommonMessage)});
const settings = t(${JSON.stringify(reportedSettingsMessage)});
const backslash = t(${JSON.stringify(backslashKey)});
const production = t(${JSON.stringify(productionLabel)});
const download = t(${JSON.stringify(downloadPrompts)});
const permission = t(${JSON.stringify(permissionMessage)});
${domainQuotedMessages.map((key, index) => {
  const names = sourcePlaceholders(key);
  const values = names.length ? `, { ${names.map((name) => `${name}: "value"`).join(", ")} }` : "";
  return `const domain${index} = t(${JSON.stringify(key)}${values});`;
}).join("\n")}
const descriptor = t({ key: ${JSON.stringify(descriptorKey)}, one: ${JSON.stringify(descriptorOne)}, other: ${JSON.stringify(descriptorKey)} }, ${callValues});
const defaultDescriptor = t({ one: ${JSON.stringify(one)}, other: ${JSON.stringify(defaultOther)} }, { count });
const richMessage = rich(${JSON.stringify(richKey)}, ${richValues});
const enumMessage = enumLabel("READY", { READY: ${JSON.stringify(enumKey)} });
${comment}`;
  }
  try {
    writeFileSync(adapter, originalAdapter + instrumentation());
    updateJson(catalogFile, (catalog) => {
      for (const key of [reportedCommonMessage, reportedSettingsMessage, backslashKey, enumKey, productionLabel, downloadPrompts, permissionMessage]) catalog[key] = "翻译";
      for (const key of domainQuotedMessages) {
        catalog[key] = `${sourcePlaceholders(key).map((name) => `{${name}}`).join(" ")} 翻译`;
      }
      catalog[descriptorKey] = "{count} 个描述项";
      catalog[defaultOther] = "{count} 个默认项";
      catalog[richKey] = "使用{foldersLink}";
    });
    const valid = auditLocalization({ root: directory });
    assert.equal(valid.ok, true, valid.errors.join("\n"));

    writeFileSync(adapter, originalAdapter + instrumentation({
      callValues: "{}", richValues: "{}", one: "Default item", comment: '// t("Comment only");',
    }));
    updateJson(catalogFile, (catalog) => {
      delete catalog[reportedCommonMessage];
      delete catalog[richKey];
      catalog[descriptorKey] = "描述项";
      catalog["Comment only"] = "仅注释";
    });
    const invalid = auditLocalization({ root: directory });
    assert.equal(invalid.ok, false);
    for (const expected of [
      `Missing catalog key for home: ${reportedCommonMessage}`,
      `Missing catalog key for home: ${richKey}`,
      `Placeholder mismatch: home/${descriptorKey}`,
      `Call-site placeholder mismatch for ${descriptorKey} in home.mjs`,
      `Call-site placeholder mismatch for ${richKey} in home.mjs`,
      `Descriptor placeholder mismatch for ${defaultOther} in home.mjs`,
      "Stale catalog key: home/Comment only",
    ]) {
      assert(invalid.errors.includes(expected), `${expected}\n${invalid.errors.join("\n")}`);
    }
    assert(!invalid.errors.some((error) => error.includes('\\"')));
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test("resolved finite dynamic keys provide stale-catalog provenance", async () => {
  const { auditLocalization } = await import(`${localization}/audit.mjs`);
  const { localizationDomains } = await import(`${localization}/manifest.mjs`);
  const directory = createLocalizationFixture();
  const adapter = path.join(directory, "localization/adapters/home.mjs");
  const catalogFile = path.join(directory, "overlay/src/confuse/i18n/catalogs/zh-CN/home.json");
  const dynamicKeys = ['Dynamic "quoted" organization\'s key', "Dynamic C:\\Temp\\key"];
  const home = localizationDomains.find((entry) => entry.domain === "home");
  const previous = home.coverage.dynamicKeys;
  home.coverage.dynamicKeys = [...previous ?? [], { domain: "home", expression: "serverValue", keys: dynamicKeys }];
  try {
    writeFileSync(adapter, readFileSync(adapter, "utf8") + "\nconst dynamic = t(serverValue);\n");
    updateJson(catalogFile, (catalog) => {
      for (const key of dynamicKeys) catalog[key] = "动态翻译";
    });
    const valid = auditLocalization({ root: directory });
    assert.equal(valid.ok, true, valid.errors.join("\n"));
    assert(valid.resolvedDynamicKeys.some((item) => item.domain === "home" && item.expression === "serverValue" && item.keyCount === 2));

    updateJson(catalogFile, (catalog) => { catalog["Unreferenced dynamic key"] = " stale "; });
    const invalid = auditLocalization({ root: directory });
    assert(invalid.errors.includes("Stale catalog key: home/Unreferenced dynamic key"));
    assert(!invalid.errors.some((error) => dynamicKeys.some((key) => error === `Stale catalog key: home/${key}`)));
  } finally {
    if (previous === undefined) delete home.coverage.dynamicKeys;
    else home.coverage.dynamicKeys = previous;
    rmSync(directory, { recursive: true, force: true });
  }
});

test("generated adapter reports provide validated stale-catalog provenance", async () => {
  const { createAdapterContext } = await import(`${localization}/adapt.mjs`);
  const { auditLocalization } = await import(`${localization}/audit.mjs`);
  const directory = createLocalizationFixture();
  const source = path.join(directory, "generated-source");
  const file = path.join(source, "feature/page.tsx");
  const catalogFile = path.join(directory, "overlay/src/confuse/i18n/catalogs/zh-CN/settings-account.json");
  const reportFile = path.join(directory, ".workspace/web/confuse-localization.json");
  const descriptorKey = '{count} generated "items"';
  const descriptorOne = '{count} generated "item"';
  const enumKey = 'Generated organization\'s "Ready"';
  try {
    mkdirSync(path.dirname(file), { recursive: true });
    const original = `const loading = "Loading...";\nconst descriptor = { key: ${JSON.stringify(descriptorKey)}, one: ${JSON.stringify(descriptorOne)}, other: ${JSON.stringify(descriptorKey)} };\nconst label = ${JSON.stringify(enumKey)};`;
    const transformed = `const loading = t("Loading...");\nconst descriptor = t({ key: ${JSON.stringify(descriptorKey)}, one: ${JSON.stringify(descriptorOne)}, other: ${JSON.stringify(descriptorKey)} }, { count });\nconst label = enumLabel("READY", { READY: ${JSON.stringify(enumKey)} });`;
    writeFileSync(file, original);
    const context = createAdapterContext({ src: source, domain: "settings-account", targets: ["feature/**"] });
    context.replace("feature/page.tsx", original, transformed);
    const generated = context.report();
    assert.deepEqual(generated.sourceKeys, ["Loading...", descriptorKey, enumKey].sort());

    updateJson(catalogFile, (catalog) => {
      catalog["Loading..."] = "加载中...";
      catalog[descriptorKey] = "{count} 个生成项";
      catalog[enumKey] = "已就绪";
    });
    mkdirSync(path.dirname(reportFile), { recursive: true });
    writeFileSync(reportFile, JSON.stringify({ domains: [generated] }));
    const valid = auditLocalization({ root: directory });
    assert.equal(valid.ok, true, valid.errors.join("\n"));

    updateJson(catalogFile, (catalog) => {
      catalog[descriptorKey] = "生成项";
      catalog["Unreported generated"] = "未报告";
    });
    writeFileSync(reportFile, JSON.stringify({ domains: [
      { ...generated, sourceKeys: [...generated.sourceKeys, "Missing generated"] },
      { domain: "unknown", sourceKeys: ["Unreported generated"] },
    ] }));
    const invalid = auditLocalization({ root: directory });
    for (const expected of [
      `Placeholder mismatch: settings-account/${descriptorKey}`,
      "Adapted source key is absent from domain/common catalogs: settings-account/Missing generated",
      "Adaptation report has unknown domain: unknown",
      "Stale catalog key: settings-account/Unreported generated",
    ]) {
      assert(invalid.errors.includes(expected), `${expected}\n${invalid.errors.join("\n")}`);
    }
    assert(!invalid.errors.includes("Stale catalog key: settings-account/Loading..."));
    assert(!invalid.errors.includes(`Stale catalog key: settings-account/${descriptorKey}`));
    assert(!invalid.errors.includes(`Stale catalog key: settings-account/${enumKey}`));
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
