const assert = require("node:assert/strict");
const { existsSync, readFileSync } = require("node:fs");
const path = require("node:path");
const test = require("node:test");

const domain = "annotation";
const catalogPath = path.join(__dirname, "../next/overlay/src/confuse/i18n/catalogs/zh-CN/annotation.json");
const catalog = JSON.parse(readFileSync(catalogPath, "utf8"));
const messages = "../next/overlay/src/confuse/i18n/messages.mjs";

const routeStates = {
  "annotation-queues/index.tsx": {
    populated: ["Annotation Queues", "Name", "Description", "Completed Items", "Pending Items", "Score Configs", "Created", "Process", "Process queue", "Actions"],
    create: ["New queue", "New annotation queue", "Queue settings", "Description (optional)", "Choose the fields annotators will fill in.", "Create queue", "Save queue"],
    validation: ["Add or create at least one score config.", "Queue name already exists."],
    assignment: ["User assignments", "Users to assign", "Search users to add...", "Loading users...", "No users found.", "Assigned to ({count})", "Unnamed User", "Removed assignment", "User removed from queue successfully"],
    error: ["Operation failed", "Failed to create or update queue or assign users. Please try again."],
    permission: ["You don't have permission to create annotation queues.", "You don't have permission to edit annotation queues."],
  },
  "annotation-queues/[queueId]/index.tsx": {
    populated: ["Queue setup", "Settings", "Annotation panel", "Id", "Type", "Source", "Source ID", "Status", "Completed At", "Completed by"],
    empty: ["Add traces and/or observations to your annotation queue to have them annotated by your team across predefined dimensions.", "No matching score configs."],
    setup: ["User assignment", "Queue score configs", "Choose and arrange the score configs annotators fill out for items in this queue.", "Save changes", "Discard"],
    validation: ["Add at least one score config before saving.", "Queue name already exists."],
    error: ["Could not load queue setup.", "Could not save queue setup. Your changes are still here. Try again.", "Retry"],
    scoreConfigs: ["Queue score config order", "Find a score config...", "Archived", "Add score config", "Add score", "Selected score configs", "Edit score config {name}", "Remove {name} from queue", "Remove score configs from queue?"],
    sessionViews: ["Session view", "Default session view", "Create view", "Edit view", "Could not load saved views.", "You don't have permission to choose saved views."],
    deletion: ["Delete queue items", "Actions ({count} selected)", "Delete {count} item(s)", "Missing permission to delete queue items"],
  },
  "annotation-queues/[queueId]/items/index.tsx": {
    loading: ["Unable to load the annotation queue.", "Try again", "Loading..."],
    empty: ["All queue items processed", "There are no more items left to annotate."],
    navigation: ["Previous item", "Skip to next item", "complete + next", "skip", "Mark Completed", "Completed"],
    shortcuts: ["Keyboard shortcuts", "Show keyboard shortcuts", "Navigate", "Complete & go to next item", "Score the item", "Move between score fields", "Select an option on the focused field", "Edit a field / open a dropdown", "Commit a number / leave a text field", "Bare {enter} inside a text field (e.g. Feedback) inserts a new line — use {complete} to complete."],
    errors: ["Could not open the queue item. Try again.", "Could not complete this item. Try again.", "Could not complete this item. {detail} Try again.", "Item completed, but the queue could not refresh. Try again to continue."],
  },
  "annotation-queues/[queueId]/items/[itemId].tsx": {
    trace: ["Trace", "Trace:", "Trace: {id}", "Observation: {id}", "{type} not found. Likely deleted."],
    session: ["Session ID", "Session: {id}", "Env: {environment}", "Total traces: {count}", "Custom session view", "Load {count} More", "Failed to load traces for this session."],
    drawer: ["Currently edited by {name}", "Other scores", "Eval, API, and annotation scores outside this queue. Read-only."],
    corrections: ["Output corrections", "Corrections apply to a trace’s or observation’s entire output, not individual conversation messages. Changes are saved automatically.", "Failed to load output corrections.", "No outputs available to correct here. {link} to inspect its output and correction options.", "Output correction for {name}", "Open trace", "Open observation", "Original output preview only. Open the observation for its full output; the correction editor starts empty rather than copying a truncated output.", "Showing the first 50 observations. {link} for the remaining observations."],
    deleted: ["Item has been {deleted}. Previously added scores and underlying reference trace are unaffected by this action.", "deleted from annotation queue"],
  },
  "composed queue dialogs": {
    add: ["Add to Annotation Queue", "Create new queue", "Select...", "Batch action is in progress, please wait.", "Confirm"],
    remove: ["Remove from annotation queue", "Are you sure you want to remove this item from the queue \"{name}\"?", "Remove"],
    search: ["Annotation queue", "Search annotation queues…", "Annotation queues are loading.", "No queues defined", "No annotation queues are defined."],
    permission: ["You don't have permission to add items to annotation queues.", "Missing permission to delete queue items"],
  },
};

test("annotation adapter, catalog, four routes and completed coverage contract", async () => {
  const { localizationDomains, routeOwners } = await import("../next/localization/manifest.mjs");
  const entry = localizationDomains.find((candidate) => candidate.domain === domain);
  assert(entry);
  assert.equal(entry.coverage.pending, false);
  assert.deepEqual(entry.coverage.dynamicKeys, []);
  assert.deepEqual(entry.targets, ["features/annotation-queues/**", "packages/shared/src/features/annotation/**"]);
  assert.deepEqual(routeOwners.filter((owner) => owner.owner === domain).map((owner) => owner.route), [
    "project/[projectId]/annotation-queues/index.tsx",
    "project/[projectId]/annotation-queues/[queueId]/index.tsx",
    "project/[projectId]/annotation-queues/[queueId]/items/index.tsx",
    "project/[projectId]/annotation-queues/[queueId]/items/[itemId].tsx",
  ]);
  assert.equal(typeof (await import(`../next/localization/adapters/${domain}.mjs`)).adapt, "function");
  const report = (await import("../next/localization/audit.mjs")).auditLocalization();
  assert.deepEqual(report.errors.filter((error) => error.includes(domain)), []);
});

test("every annotation route and composed UI state has owned Chinese messages", () => {
  for (const [route, states] of Object.entries(routeStates)) {
    for (const [state, keys] of Object.entries(states)) {
      for (const key of keys) {
        assert(Object.hasOwn(catalog, key), `${route}/${state}: ${key}`);
        assert(catalog[key].trim().length > 0, `${route}/${state}: ${key}`);
      }
    }
  }
});

test("English fallback is exact and every zh-CN placeholder set matches", async () => {
  const { translateMessage } = await import(messages);
  const { placeholders } = await import("../next/localization/audit.mjs");
  for (const [key, translation] of Object.entries(catalog)) {
    assert.deepEqual(placeholders(translation), placeholders(key), key);
    assert.equal(translateMessage("en", key, { domain, collectMissing: false }), key);
    assert.equal(translateMessage("zh-CN", key, { domain, collectMissing: false }), translation);
  }
});

test("item, option, trace and user counts are natural in Chinese with English 0/1/2 fallback", async () => {
  const { translateMessage } = await import(messages);
  const cases = [
    {
      message: { key: "Delete {count} item(s)", one: "Delete {count} item", other: "Delete {count} items" },
      english: (count) => `Delete ${count} ${count === 1 ? "item" : "items"}`,
      chinese: (count) => `删除 ${count} 项`,
    },
    {
      message: { key: "Categorical · {count} options", one: "Categorical · {count} option", other: "Categorical · {count} options" },
      english: (count) => `Categorical · ${count} ${count === 1 ? "option" : "options"}`,
      chinese: (count) => `分类 · ${count} 个选项`,
    },
    {
      message: { key: "{count} more assigned users", one: "{count} more assigned user", other: "{count} more assigned users" },
      english: (count) => `${count} more assigned ${count === 1 ? "user" : "users"}`,
      chinese: (count) => `还有 ${count} 位已分配用户`,
    },
    {
      message: { key: "Load {count} More", one: "Load {count} More", other: "Load {count} More" },
      english: (count) => `Load ${count} More`,
      chinese: (count) => `再加载 ${count} 条`,
    },
  ];
  for (const { message, english, chinese } of cases) {
    for (const count of [0, 1, 2]) {
      assert.equal(translateMessage("en", message, { domain, substitutions: { count }, collectMissing: false }), english(count));
      assert.equal(translateMessage("zh-CN", message, { domain, substitutions: { count }, collectMissing: false }), chinese(count));
    }
  }
  for (const count of [0, 1, 2]) {
    assert.equal(translateMessage("zh-CN", "Assigned to ({count})", { domain, substitutions: { count }, collectMissing: false }), `已分配给 ${count} 人`);
    assert.equal(translateMessage("zh-CN", "Actions ({count} selected)", { domain, substitutions: { count }, collectMissing: false }), `操作（已选 ${count} 项）`);
  }
});

test("queue, user and Score Config names, IDs, environments and raw enum values stay unchanged", async () => {
  const { translateEnumLabel, translateMessage } = await import(messages);
  const values = {
    name: "客服 Queue / 中文 {raw}",
    id: "queue-123 / observation_456",
    environment: "production-eu",
    detail: "Helpfulness: saved Score comment / 中文.",
    type: "调用链",
  };
  assert.equal(translateMessage("zh-CN", "Currently edited by {name}", { domain, substitutions: values, collectMissing: false }), "当前由 客服 Queue / 中文 {raw} 编辑");
  assert.equal(translateMessage("zh-CN", "Edit score config {name}", { domain, substitutions: values, collectMissing: false }), "编辑评分配置 客服 Queue / 中文 {raw}");
  assert.equal(translateMessage("zh-CN", "Observation: {id}", { domain, substitutions: values, collectMissing: false }), "观测记录：queue-123 / observation_456");
  assert.equal(translateMessage("zh-CN", "Env: {environment}", { domain, substitutions: values, collectMissing: false }), "环境：production-eu");
  assert.equal(translateMessage("zh-CN", "Could not complete this item. {detail} Try again.", { domain, substitutions: values, collectMissing: false }), "无法完成此条目。Helpfulness: saved Score comment / 中文. 请重试。");
  const labels = { TRACE: "trace", OBSERVATION: "observation", SESSION: "session" };
  assert.equal(translateEnumLabel("zh-CN", domain, "TRACE", labels, { collectMissing: false }), "调用链");
  assert.equal(translateEnumLabel("en", domain, "TRACE", labels, { collectMissing: false }), "trace");
  assert.equal(translateEnumLabel("zh-CN", domain, "RAW_SERVER_ENUM", labels, { collectMissing: false }), "RAW_SERVER_ENUM");
});

test("annotation timestamps preserve date and time-of-day in both locales", async () => {
  const { formatLocaleDate } = await import(messages);
  const timestamp = "2024-01-02T03:04:05.000Z";
  const options = {
    year: "numeric",
    month: "numeric",
    day: "numeric",
    hour: "numeric",
    minute: "numeric",
    second: "numeric",
    timeZone: "UTC",
  };
  for (const locale of ["en", "zh-CN"]) {
    const formatted = formatLocaleDate(locale, new Date(timestamp), options);
    assert.match(formatted, /0?3:04:05/, `${locale}: ${formatted}`);
    assert.match(formatted, /2024/, `${locale}: ${formatted}`);
  }
  assert.equal(
    formatLocaleDate("en", new Date(timestamp), options),
    new Date(timestamp).toLocaleString("en-US", options),
  );

  const adapter = readFileSync(path.join(__dirname, "../next/localization/adapters/annotation.mjs"), "utf8");
  for (const call of [
    "formatDate(item.createdAt,",
    "formatDate(item.completedAt,",
    "formatDate(trace.timestamp,",
    "formatDate(observation.startTime,",
  ]) {
    const start = adapter.indexOf(call);
    assert(start >= 0, call);
    assert(adapter.slice(start, start + 220).includes('second: "numeric"'), call);
  }
});

test("rich messages preserve structured links and keyboard nodes", async () => {
  const { translateRichMessage } = await import(messages);
  const link = { href: "/project/p1/traces/trace-1", label: "打开调用链" };
  const output = translateRichMessage("zh-CN", "No outputs available to correct here. {link} to inspect its output and correction options.", {
    domain,
    substitutions: { link },
    collectMissing: false,
  });
  assert(output.includes(link));
  assert.equal(link.href, "/project/p1/traces/trace-1");
  const enter = { keys: ["Enter"] };
  const complete = { keys: ["Mod", "Enter"] };
  const shortcut = translateRichMessage("zh-CN", "Bare {enter} inside a text field (e.g. Feedback) inserts a new line — use {complete} to complete.", {
    domain,
    substitutions: { enter, complete },
    collectMissing: false,
  });
  assert(shortcut.includes(enter));
  assert(shortcut.includes(complete));
  assert.deepEqual(enter.keys, ["Enter"]);
  assert.deepEqual(complete.keys, ["Mod", "Enter"]);
});

test("coverage uses exact server/saved-name ignores and leaves onboarding to common", async () => {
  const { coverage } = await import("../next/localization/coverage/annotation.mjs");
  const { ownersForStagedFile } = await import("../next/localization/ownership.mjs");
  assert.deepEqual(ownersForStagedFile("components/onboarding/AnnotationQueuesOnboarding.tsx"), ["common"]);
  assert(coverage.notes.includes("common-owned"));
  assert(coverage.reviewedIgnores.length > 0);
  for (const rule of coverage.reviewedIgnores) {
    assert(rule.file && !rule.file.includes("*"));
    assert(typeof rule.text === "string" && rule.text.length > 0);
    assert(rule.kind);
    assert(["server-value", "saved-name"].includes(rule.reason));
  }
  assert(coverage.reviewedIgnores.some((rule) => rule.file.endsWith("annotationQueuesRouter.ts") && rule.reason === "server-value"));
  assert(coverage.reviewedIgnores.some((rule) => rule.file.endsWith("QueueItems.tsx") && rule.reason === "saved-name"));
});

test("staged annotation closures have zero owned unreviewed candidates when a stage is present", async (context) => {
  const web = path.join(__dirname, "../next/.workspace/web");
  if (!existsSync(path.join(web, "confuse-upstream.json")) || !existsSync(path.join(web, "confuse-localization.json"))) {
    context.skip("Run node next/build.mjs --stage to enable the real-source integration assertion");
    return;
  }
  const { collectRouteCoverage, evaluateRouteCoverage } = await import("../next/localization/route-coverage.mjs");
  const { catalogs, legacyCatalog } = await import("../next/overlay/src/confuse/i18n/catalog.mjs");
  const closures = collectRouteCoverage(web);
  const evaluated = evaluateRouteCoverage(closures, { catalogs, legacy: legacyCatalog });
  assert.deepEqual(evaluated.unreviewed.filter((candidate) => candidate.owner === domain), []);
  assert.deepEqual(evaluated.dynamicCalls.filter((call) => call.owner === domain), []);
  assert.deepEqual(evaluated.errors.filter((error) => error.includes("annotation")), []);
  for (const route of Object.keys(routeStates).filter((route) => route.endsWith(".tsx"))) {
    const ownedRoute = `project/[projectId]/${route}`;
    assert(closures.routes[ownedRoute]?.length > 0, ownedRoute);
  }
  const report = JSON.parse(readFileSync(path.join(web, "confuse-localization.json"), "utf8"));
  const adaptation = report.domains.find((candidate) => candidate.domain === domain);
  const ts = require("../next/node_modules/typescript");
  for (const file of adaptation.files.filter((file) => file.endsWith(".tsx"))) {
    const filename = path.join(web, "src", file);
    const source = ts.createSourceFile(filename, readFileSync(filename, "utf8"), ts.ScriptTarget.Latest, true);
    const visit = (node, functionDepth) => {
      const depth = ts.isFunctionLike(node) ? functionDepth + 1 : functionDepth;
      if (ts.isCallExpression(node) && node.expression.getText(source) === "useDesktopLocale") {
        assert(depth > 0, `module-scope locale hook in ${file}:${source.getLineAndCharacterOfPosition(node.getStart()).line + 1}`);
      }
      ts.forEachChild(node, (child) => visit(child, depth));
    };
    visit(source, 0);
  }
  assert(adaptation.files.includes("features/annotation-queues/pages/AnnotationQueues.tsx"));
  assert(adaptation.files.includes("features/annotation-queues/pages/QueueItems.tsx"));
  assert(adaptation.files.includes("features/annotation-queues/components/AnnotationQueueItemPage.tsx"));
  assert(adaptation.files.includes("features/annotation-queues/components/processors/components/ConnectedSessionOutputCorrectionsDialog/ConnectedSessionOutputCorrectionsDialog.tsx"));
  for (const key of adaptation.sourceKeys) assert(Object.hasOwn(catalog, key), key);
});
