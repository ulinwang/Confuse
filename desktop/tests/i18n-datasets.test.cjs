const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { existsSync, mkdtempSync, readFileSync, rmSync } = require("node:fs");
const { createRequire } = require("node:module");
const { tmpdir } = require("node:os");
const path = require("node:path");
const test = require("node:test");

const domain = "datasets";
const root = path.join(__dirname, "../next");
const catalog = JSON.parse(readFileSync(path.join(root, "overlay/src/confuse/i18n/catalogs/zh-CN/datasets.json"), "utf8"));

test("datasets adapter, catalog and coverage contract", async () => {
  const { localizationDomains } = await import("../next/localization/manifest.mjs");
  const entry = localizationDomains.find((candidate) => candidate.domain === domain);
  assert(entry);
  assert.equal(entry.coverage.pending, false);
  assert.equal(entry.routes.length, 9);
  assert.equal(typeof (await import(`../next/localization/adapters/${domain}.mjs`)).adapt, "function");
  const report = (await import("../next/localization/audit.mjs")).auditLocalization();
  assert.deepEqual(report.errors.filter((error) => error.includes(domain)), []);
});

test("all nine dataset routes and legacy redirect destinations remain explicit", async () => {
  const { localizationDomains, routeRedirects } = await import("../next/localization/manifest.mjs");
  const entry = localizationDomains.find((candidate) => candidate.domain === domain);
  assert.deepEqual(entry.routes, [
    "project/[projectId]/datasets/index.tsx",
    "project/[projectId]/datasets/[datasetId]/index.tsx",
    "project/[projectId]/datasets/[datasetId]/items/index.tsx",
    "project/[projectId]/datasets/[datasetId]/items/[itemId]/index.tsx",
    "project/[projectId]/datasets/[datasetId]/items/[itemId]/runs.tsx",
    "project/[projectId]/datasets/[datasetId]/runs/[runId].tsx",
    "project/[projectId]/datasets/[datasetId]/experiments/index.tsx",
    "project/[projectId]/datasets/[datasetId]/compare/index.tsx",
    "project/[projectId]/datasets/[datasetId]/compare/charts.tsx",
  ]);
  const redirects = new Map(routeRedirects.filter((item) => item.route.includes("/datasets/")).map((item) => [item.route, item.destination]));
  assert.equal(redirects.get("project/[projectId]/datasets/[datasetId]/index.tsx"), "/project/{projectId}/datasets/{datasetId}/items");
  assert.match(redirects.get("project/[projectId]/datasets/[datasetId]/items/[itemId]/runs.tsx"), /v4: .*items\/\{itemId\}; v3: legacy/);
  assert.match(redirects.get("project/[projectId]/datasets/[datasetId]/runs/[runId].tsx"), /v4: .*experiments\/results; v3: legacy/);
});

test("dataset terminology, version/compare states and saved values stay distinct", async () => {
  const { translateMessage, translateRichMessage } = await import("../next/overlay/src/confuse/i18n/messages.mjs");
  const zh = (key, substitutions) => translateMessage("zh-CN", key, { domain, substitutions, collectMissing: false });
  assert.equal(zh("Dataset Item"), "数据集条目");
  assert.equal(zh("Trace"), "调用链");
  assert.equal(catalog["Delete Dataset Run"], "删除数据集运行");
  assert.equal(catalog["Delete Experiments"], "删除实验");
  assert.equal(catalog["Experiment run details"], "实验运行详情");
  assert.equal(zh("Compare runs: {datasetName}", { datasetName: "客户/原始 {ID}" }), "比较数据集运行：客户/原始 {ID}");
  assert.equal(zh("Compare experiments: {datasetName}", { datasetName: "客户/原始 {ID}" }), "比较实验：客户/原始 {ID}");
  assert.equal(zh("Item does not exist at this version"), "条目在此版本中不存在");
  assert.equal(zh("Item unchanged in this version"), "条目在此版本中未更改");
  assert.equal(zh("Cannot show diff"), "无法显示差异");
  assert.equal(zh("All charts hidden. Enable them in the Charts dropdown."), "所有图表均已隐藏。请在“图表”下拉菜单中启用。");
  assert.equal(zh("Select more than one run to generate charts."), "请选择多个运行以生成图表。");
  assert.equal(zh("Version timestamp: {timestamp}", { timestamp: "2026-01-02T03:04:05.000Z" }), "版本时间戳：2026-01-02T03:04:05.000Z");
  assert.equal(zh("Trace: {traceId}, Observation: {observationId}", { traceId: "trace-raw", observationId: "obs-raw" }), "调用链：trace-raw，观测记录：obs-raw");
  assert.equal(zh("You don't have permission to duplicate this dataset."), "您没有复制此数据集的权限。");
  assert.deepEqual(translateRichMessage("zh-CN", "Use slashes '/' in dataset names to organize them into {folders}.", { domain, substitutions: { folders: "文件夹" }, collectMissing: false }), ["在数据集名称中使用 '/' 来组织", "文件夹", "。"]);
  const csvTip = 'When a single csv column is mapped to a dataset item field, wrap its value in an object instead of using the raw value. Example: {"columnName": "value"} instead of "value"';
  assert(zh(csvTip).includes('{"columnName": "value"} 而非 "value"'));
});

test("dataset counts have complete English one/other and natural Chinese templates", async () => {
  const { translateMessage } = await import("../next/overlay/src/confuse/i18n/messages.mjs");
  const cases = [
    ["{count} version", "{count} versions", "{count} 个版本"],
    ["Add {count} observation", "Add {count} observations", "添加 {count} 条观测记录"],
    ["{count} item failed validation.", "{count} items failed validation.", "{count} 个条目未通过校验。"],
    ["This action cannot be undone and removes all the data associated with {count} dataset run.", "This action cannot be undone and removes all the data associated with {count} dataset runs.", "此操作无法撤销，并将删除与 {count} 个数据集运行关联的所有数据。"],
  ];
  for (const [one, other, chinese] of cases) {
    for (const count of [0, 1, 2]) {
      const source = count === 1 ? one : other;
      assert.equal(translateMessage("en", source, { domain, substitutions: { count }, collectMissing: false }), source.replaceAll("{count}", String(count)));
      assert.equal(translateMessage("zh-CN", source, { domain, substitutions: { count }, collectMissing: false }), chinese.replaceAll("{count}", String(count)));
    }
  }
  assert.equal(catalog["{count} change since this version"], "自该版本以来有 {count} 项更改");
  assert.equal(catalog["{count} changes since this version"], "自该版本以来有 {count} 项更改");
  assert.equal(catalog["{count} upsert"], "{count} 次新增或更新");
  assert.equal(catalog["{count} deletes"], "{count} 次删除");
});

test("every dataset catalog entry has exact English fallback and matching placeholders", async () => {
  const { placeholders } = await import("../next/localization/audit.mjs");
  const { translateMessage } = await import("../next/overlay/src/confuse/i18n/messages.mjs");
  for (const [key, translation] of Object.entries(catalog)) {
    assert.equal(typeof translation, "string");
    assert(translation.length > 0);
    assert.deepEqual(placeholders(translation), placeholders(key), key);
    assert.equal(translateMessage("en", key, { domain, collectMissing: false }), key);
  }
});

test("staged strict route coverage has no unreviewed datasets candidates", async () => {
  const web = path.join(root, ".workspace/web");
  if (!existsSync(path.join(web, "confuse-upstream.json"))) return;
  const { localizationDomains } = await import("../next/localization/manifest.mjs");
  if (localizationDomains.find((entry) => entry.domain === domain).coverage.pending) return;
  const { auditLocalization } = await import("../next/localization/audit.mjs");
  const report = auditLocalization({ requireComplete: true });
  assert(report.routeCoverage);
  assert.deepEqual(report.routeCoverage.unreviewed.filter((candidate) => candidate.owner === domain), []);
  const ownedErrors = report.errors.filter((error) => error.includes(`(${domain},`) || error.startsWith(`Unresolved route dynamic-key set: ${domain}/`));
  assert.deepEqual(ownedErrors, []);
});

test("CSV/import/submission and owned diff data helpers remain byte-identical", async () => {
  const web = path.join(root, ".workspace/web");
  const checkout = path.join(root, ".source");
  if (!existsSync(web) || !existsSync(checkout)) return;
  const { revision } = await import("../next/source.mjs");
  const untouched = [
    "features/datasets/lib/csv/helpers.ts",
    "features/datasets/components/submitDatasetItems.ts",
    "features/datasets/utils/parseDatasetJson.ts",
    "features/datasets/lib/calculateBaselineDiff.ts",
    "features/datasets/lib/computeScoreDiffs.ts",
  ];
  for (const file of untouched) {
    const original = execFileSync("git", ["-C", checkout, "show", `${revision}:web/src/${file}`], { encoding: "utf8" });
    const staged = readFileSync(path.join(web, "src", file), "utf8");
    assert.equal(staged, original, file);
  }
  const utils = readFileSync(path.join(web, "src/features/datasets/utils/datasetItemUtils.ts"), "utf8");
  assert(utils.includes("return JSON.stringify(data, null, 2);"));
  const fixture = { input: { text: "原始 {value}\n\"CSV\"", values: [0, null, true] }, expectedOutput: " London ", metadata: { "metadata.region": "eu" } };
  const serialized = JSON.stringify(fixture, null, 2);
  assert.equal(JSON.stringify(JSON.parse(serialized), null, 2), serialized);
});


test("valid Add Observations submissions reach the callback with identical mapping/config payloads", async () => {
  const entry = path.join(root, ".workspace/web/src/features/batch-actions/components/AddObservationsToDatasetDialog/submitDatasetBatch.ts");
  if (!existsSync(entry)) return;
  const directory = mkdtempSync(path.join(tmpdir(), "confuse-dataset-submit-"));
  const outfile = path.join(directory, "submitDatasetBatch.cjs");
  try {
    const requireNext = createRequire(path.join(root, "package.json"));
    const { build } = requireNext("esbuild");
    await build({
      entryPoints: [entry],
      outfile,
      bundle: true,
      platform: "node",
      format: "cjs",
      target: "node20",
      plugins: [{
        name: "dataset-shared-fixture",
        setup(builder) {
          builder.onResolve({ filter: /^@langfuse\/shared$/ }, () => ({ path: "shared", namespace: "fixture" }));
          builder.onLoad({ filter: /.*/, namespace: "fixture" }, () => ({
            contents: `
              export const FieldMappingConfigSchema = { safeParse: () => ({ success: true }) };
              export function applyFieldMappingConfig({ observation, config, defaultSourceField }) {
                return {
                  value: config.mode === "full" ? observation[defaultSourceField] : undefined,
                  errors: [],
                  misses: [],
                };
              }
              export function validateFieldAgainstSchema() { return { isValid: true, errors: [] }; }
            `,
            loader: "js",
          }));
        },
      }],
    });
    const { submitDatasetBatch } = require(outfile);
    const { createLocaleHelpers } = await import("../next/overlay/src/confuse/i18n/messages.mjs");

    for (const locale of ["en", "zh-CN"]) {
      const mapping = {
        input: { mode: "full" },
        expectedOutput: { mode: "full" },
        metadata: { mode: "none" },
      };
      const dataset = { id: "dataset/raw-id", name: "原始 {Dataset}", inputSchema: null, expectedOutputSchema: null };
      const observation = { id: "observation/raw-id", input: { question: "原始 {value}" }, output: { answer: "London" }, metadata: { region: "eu" } };
      const originalQuery = { filter: [{ column: "name", operator: "=", value: "原始", type: "string" }] };
      const selectedObservationIds = ["observation/raw-id", "observation/other-id"];
      const selectAll = locale === "zh-CN";
      const snapshots = structuredClone({ mapping, dataset, observation, originalQuery, selectedObservationIds });
      const calls = [];
      const actions = {
        startSubmission() { calls.push(["startSubmission"]); return true; },
        scheduled(id, value) { calls.push(["scheduled", id, value]); },
        submissionFailed() { assert.fail("valid submission must not fail"); },
      };
      const submitCalls = [];
      let successCount = 0;
      await submitDatasetBatch({
        projectId: "project/raw-id",
        store: { getState: () => ({ mapping, actions }) },
        dataset,
        observation,
        source: { query: originalQuery, selectAll, selectedObservationIds },
        submit: async (input) => { submitCalls.push(input); return { id: "batch/raw-id" }; },
        onSuccess: () => { successCount += 1; },
        t: createLocaleHelpers(locale, { domain }).t,
      });

      assert.equal(submitCalls.length, 1, locale);
      const expectedQuery = selectAll ? originalQuery : {
        ...originalQuery,
        filter: [
          ...originalQuery.filter,
          { column: "id", operator: "any of", value: selectedObservationIds, type: "stringOptions" },
        ],
      };
      assert.deepEqual(submitCalls[0], {
        projectId: "project/raw-id",
        query: expectedQuery,
        config: { datasetId: dataset.id, datasetName: dataset.name, mapping },
      }, locale);
      assert.equal(submitCalls[0].config.mapping, mapping);
      assert.deepEqual(calls, [["startSubmission"], ["scheduled", "batch/raw-id", dataset]], locale);
      assert.equal(successCount, 1, locale);
      assert.deepEqual({ mapping, dataset, observation, originalQuery, selectedObservationIds }, snapshots, locale);
    }
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});
