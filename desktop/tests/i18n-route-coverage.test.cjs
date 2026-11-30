const assert = require("node:assert/strict");
const test = require("node:test");
const ts = require("../next/node_modules/typescript");

const coverageModule = "../next/localization/route-coverage.mjs";

function analyzed(sourceText, file = "fixture.tsx") {
  return import(coverageModule).then(({ analyzeLocalizationFile }) =>
    analyzeLocalizationFile(file, ts.createSourceFile(file, sourceText, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX)));
}

function evaluate(files, catalogs, legacy = {}) {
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
