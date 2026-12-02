const assert = require("node:assert/strict");
const test = require("node:test");
const { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } = require("node:fs");
const { tmpdir } = require("node:os");
const path = require("node:path");
const ts = require("../next/node_modules/typescript");

const coverageModule = "../next/localization/route-coverage.mjs";
const defaultLegacy = JSON.parse(readFileSync(path.join(__dirname, "../next/overlay/src/confuse/messages.zh-CN.json"), "utf8"));

function analyzed(sourceText, file = "fixture.tsx") {
  return import(coverageModule).then(({ analyzeLocalizationFile }) =>
    analyzeLocalizationFile(file, ts.createSourceFile(file, sourceText, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX)));
}

function evaluate(files, catalogs, legacy = defaultLegacy) {
  return import(coverageModule).then(({ evaluateRouteCoverage }) =>
    evaluateRouteCoverage({ files }, { catalogs, legacy }));
}

test("descriptor, rich and finite enum calls validate source keys and placeholders", async () => {
  const source = `
    const { t, rich, enumLabel } = useDesktopLocale("evaluators");
    t({ one: "{count} evaluator", other: "{count} evaluators" }, { count });
    rich("Read {link}", { link: <a href="/docs">docs</a> });
    enumLabel("WARNING", { WARNING: "Warning" });
  `;
  const analysis = await analyzed(source);
  assert.equal(analysis.calls.length, 3);
  const catalogs = {
    evaluators: {
      "{count} evaluators": "{count} 个评估器",
      "Read {link}": "阅读{link}",
      Warning: "警告",
    },
    common: {},
  };
  const result = await evaluate([{ file: "fixture.tsx", owners: ["evaluators"], candidates: [], calls: analysis.calls }], catalogs);
  assert.deepEqual(result.errors, []);
});

test("descriptor, rich and enum API mismatches are rejected", async () => {
  const source = `
    const { t, rich, enumLabel } = useDesktopLocale("evaluators");
    t({ one: "{count} evaluator", other: "evaluators" }, { count });
    rich("Read {link}", {});
    enumLabel("WARNING", labels);
  `;
  const analysis = await analyzed(source);
  const result = await evaluate([{ file: "fixture.tsx", owners: ["evaluators"], candidates: [], calls: analysis.calls }], {
    evaluators: { evaluators: "评估器", "Read {link}": "阅读{link}" }, common: {},
  });
  assert(result.errors.some((error) => error.includes("descriptor placeholder mismatch")));
  assert(result.errors.some((error) => error.includes("call-site placeholder mismatch")));
  assert(result.errors.some((error) => error.includes("finite object label map")));
});

test("ASCII ellipsis states remain reviewable candidates in AST fixtures", async () => {
  const analysis = await analyzed(`
    <><p>Loading...</p><p>Redirecting...</p><p>Saving...</p><p>Loading…</p></>;
  `);
  assert.equal(analysis.candidates.length, 4);
  const result = await evaluate([{ file: "fixture.tsx", owners: ["common"], candidates: analysis.candidates, calls: [] }], { common: {} });
  assert.deepEqual(result.unreviewed.map((candidate) => candidate.text), ["Loading...", "Redirecting...", "Saving...", "Loading…"]);
});

test("raw JSX candidates require instrumentation or an exact reviewed-ignore", async () => {
  const analysis = await analyzed(`
    const { t } = useDesktopLocale();
    <Header title="Unreviewed heading" aria-label={t("Close")} />;
  `);
  assert.deepEqual(analysis.candidates.map((candidate) => candidate.text), ["Unreviewed heading"]);
  const files = [{ file: "fixture.tsx", owners: ["common"], candidates: analysis.candidates, calls: analysis.calls }];
  const catalogs = { common: {} };
  const legacy = { Close: "关闭" };
  const before = await evaluate(files, catalogs, legacy);
  assert.equal(before.unreviewed.length, 1);
  assert.deepEqual(before.errors, []);

  const { localizationDomains } = await import("../next/localization/manifest.mjs");
  const common = localizationDomains.find((entry) => entry.domain === "common");
  const previous = common.coverage.reviewedIgnores;
  common.coverage.reviewedIgnores = [{ file: "fixture.tsx", text: "Unreviewed heading", reason: "technical-value" }];
  try {
    const after = await evaluate(files, catalogs, legacy);
    assert.equal(after.unreviewed.length, 0);
    assert.deepEqual(after.errors, []);
  } finally {
    if (previous === undefined) delete common.coverage.reviewedIgnores;
    else common.coverage.reviewedIgnores = previous;
  }
});


function createRawRouteWorkspace(routeOwners, shellSurfaces) {
  const directory = mkdtempSync(path.join(tmpdir(), "confuse-i18n-raw-routes-"));
  const web = path.join(directory, "web");
  mkdirSync(web, { recursive: true });
  const entries = Object.fromEntries([...routeOwners.map(({ route }) => route), ...shellSurfaces.map(({ route }) => route)].map((route) => [route, "raw"]));
  writeFileSync(path.join(web, "confuse-upstream.json"), JSON.stringify({ revision: "raw-route-fixture", entries }));
  writeFileSync(path.join(web, "confuse-aliases.json"), "{}");
  for (const route of Object.keys(entries)) {
    const file = path.join(web, "src/pages", route);
    mkdirSync(path.dirname(file), { recursive: true });
    writeFileSync(file, 'export { default } from "@/src/raw-fixture";\n');
  }
  const sources = {
    "components/ModelParameters/LLMApiKeyComponent.tsx": "<><p>Loading...</p><p>Loading…</p></>",
    "components/table/data-table-controls.tsx": `<><p>Loading...</p><p>Loading...</p><p>Loading...</p><p>Loading...</p><p>Loading...</p><p>Loading...</p></>`,
    "features/dashboard/DashboardDetailPage.tsx": "<p>Saving...</p>",
    "features/datasets/DatasetRedirectPage.tsx": "<p>Redirecting...</p>",
    "features/evals/EvalConfigRedirectPages.tsx": `<><p>Loading...</p><p>Redirecting...</p><p>Loading...</p><p>Redirecting...</p><p>Loading...</p><p>Redirecting...</p><p>Loading...</p><p>Redirecting...</p><p>Loading...</p><p>Redirecting...</p><p>Loading...</p><p>Redirecting...</p><p>Loading...</p><p>Redirecting...</p><p>Loading...</p><p>Redirecting...</p><p>Loading...</p><p>Redirecting...</p></>`,
  };
  for (const [file, jsx] of Object.entries(sources)) {
    const absolute = path.join(web, "src", file);
    mkdirSync(path.dirname(absolute), { recursive: true });
    writeFileSync(absolute, `export default function Fixture() { return ${jsx}; }\n`);
  }
  writeFileSync(path.join(web, "src/raw-fixture.tsx"), `
    import ModelParameters from "./components/ModelParameters/LLMApiKeyComponent";
    import TableControls from "./components/table/data-table-controls";
    import Dashboard from "./features/dashboard/DashboardDetailPage";
    import DatasetRedirect from "./features/datasets/DatasetRedirectPage";
    import EvalRedirects from "./features/evals/EvalConfigRedirectPages";
    export default function RawFixture() {
      return <><ModelParameters /><TableControls /><Dashboard /><DatasetRedirect /><EvalRedirects /></>;
    }
  `);
  return { directory, web };
}

test("real collector rejects all 27 raw-route ASCII status candidates without live totals", async () => {
  const { routeOwners, shellSurfaces } = await import("../next/localization/manifest.mjs");
  const { collectRouteCoverage } = await import(coverageModule);
  const { directory, web } = createRawRouteWorkspace(routeOwners, shellSurfaces);
  try {
    const closures = collectRouteCoverage(web);
    assert.equal(Object.keys(closures.routes).length, routeOwners.length);
    assert.equal(Object.keys(closures.surfaces).length, 2);
    const ascii = closures.files.flatMap((file) => file.candidates.map((candidate) => ({ ...candidate, file: file.file })))
      .filter((candidate) => /^(?:Loading|Saving|Redirecting)\.\.\.$/.test(candidate.text));
    assert.equal(ascii.length, 27);
    const result = await evaluate(closures.files, { common: {} });
    const unreviewed = new Set(result.unreviewed.map((candidate) => `${candidate.file}:${candidate.line}:${candidate.text}`));
    for (const candidate of ascii) assert(unreviewed.has(`${candidate.file}:${candidate.line}:${candidate.text}`));
    assert.equal(result.unreviewed.length, 28);
    assert.equal(result.unowned.length, 0);
    assert.equal(result.dynamicCalls.length, 0);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});


async function withDynamicRules(rules, run) {
  const { localizationDomains } = await import("../next/localization/manifest.mjs");
  const evaluator = localizationDomains.find((entry) => entry.domain === "evaluators");
  const previous = evaluator.coverage.dynamicKeys;
  evaluator.coverage.dynamicKeys = rules;
  try {
    return await run();
  } finally {
    if (previous === undefined) delete evaluator.coverage.dynamicKeys;
    else evaluator.coverage.dynamicKeys = previous;
  }
}

async function withReviewedIgnores(rules, run) {
  const { localizationDomains } = await import("../next/localization/manifest.mjs");
  const home = localizationDomains.find((entry) => entry.domain === "home");
  const previous = home.coverage.reviewedIgnores;
  home.coverage.reviewedIgnores = rules;
  try {
    return await run();
  } finally {
    if (previous === undefined) delete home.coverage.reviewedIgnores;
    else home.coverage.reviewedIgnores = previous;
  }
}

test("isolated fixtures exempt unrelated ignores but reject stale ignores in their closure", async () => {
  const files = [{ file: "fixture.tsx", owners: ["home"], candidates: [], calls: [] }];
  const catalogs = { home: {}, common: {} };
  const unrelated = [{
    file: "packages/shared/src/domain/home-dashboard.ts",
    text: "Overview of traces, costs, scores, usage, and latencies in this project. Shown on the project home page.",
    kind: "property:description",
    reason: "managed-template",
  }];
  const isolated = await withReviewedIgnores(unrelated, () => evaluate(files, catalogs));
  assert.deepEqual(isolated.errors, []);

  const stale = [{ file: "fixture.tsx", text: "Removed source text", reason: "technical-value" }];
  const result = await withReviewedIgnores(stale, () => evaluate(files, catalogs));
  assert(result.errors.includes("Stale reviewed-ignore: home/fixture.tsx/Removed source text"));
});

test("strict rejects empty, unbounded and expressionless dynamic declarations", async () => {
  const analysis = await analyzed(`const { t } = useDesktopLocale("evaluators"); t(serverValue);`);
  const files = [{ file: "fixture.tsx", owners: ["evaluators"], candidates: [], calls: analysis.calls }];
  const catalogs = { evaluators: { Evaluators: "评估器" }, common: {} };
  for (const rule of [
    { domain: "evaluators", expression: "serverValue" },
    { domain: "evaluators", expression: "serverValue", keys: [] },
    { domain: "evaluators", expression: "serverValue", catalogs: "all" },
    { domain: "evaluators", keys: ["Evaluators"] },
  ]) {
    const result = await withDynamicRules([rule], () => evaluate(files, catalogs));
    assert(result.errors.length > 0, JSON.stringify(rule));
    assert.equal(result.resolvedDynamicCalls.length, 0, JSON.stringify(rule));
    assert.equal(result.dynamicCalls.length, 1, JSON.stringify(rule));
  }
});

test("strict validates finite dynamic keys against domain/common lookup", async () => {
  const analysis = await analyzed(`const { t } = useDesktopLocale("evaluators"); t(serverValue);`);
  const files = [{ file: "fixture.tsx", owners: ["evaluators"], candidates: [], calls: analysis.calls }];
  const valid = await withDynamicRules([{ domain: "evaluators", expression: "serverValue", keys: ["Evaluators", "Home"] }], () =>
    evaluate(files, { evaluators: { Evaluators: "评估器" }, common: { Home: "首页" } }, {}));
  assert.deepEqual(valid.errors, []);
  assert.equal(valid.resolvedDynamicCalls.length, 1);
  assert.equal(valid.resolvedDynamicCalls[0].keyCount, 2);

  const wrongDomain = await withDynamicRules([{ domain: "evaluators", expression: "serverValue", keys: ["Home"] }], () =>
    evaluate(files, { evaluators: {}, common: {} }));
  assert(wrongDomain.errors.some((error) => error.includes("dynamic key is not valid")));
  assert.equal(wrongDomain.resolvedDynamicCalls.length, 0);
});

test("strict validates dynamic source, Chinese and call-site placeholders", async () => {
  const withCount = await analyzed(`const { t } = useDesktopLocale("evaluators"); t(serverValue, { count });`);
  const files = [{ file: "fixture.tsx", owners: ["evaluators"], candidates: [], calls: withCount.calls }];
  const rule = [{ domain: "evaluators", expression: "serverValue", keys: ["{count} evaluators"] }];
  const valid = await withDynamicRules(rule, () => evaluate(files, {
    evaluators: { "{count} evaluators": "{count} 个评估器" }, common: {},
  }));
  assert.deepEqual(valid.errors, []);

  const wrongTranslation = await withDynamicRules(rule, () => evaluate(files, {
    evaluators: { "{count} evaluators": "评估器" }, common: {},
  }));
  assert(wrongTranslation.errors.some((error) => error.includes("dynamic translated placeholder mismatch")));

  const withoutValues = await analyzed(`const { t } = useDesktopLocale("evaluators"); t(serverValue);`);
  const unverifiable = await withDynamicRules(rule, () => evaluate(
    [{ file: "fixture.tsx", owners: ["evaluators"], candidates: [], calls: withoutValues.calls }],
    { evaluators: { "{count} evaluators": "{count} 个评估器" }, common: {} },
  ));
  assert(unverifiable.errors.some((error) => error.includes("not statically verifiable")));
});
