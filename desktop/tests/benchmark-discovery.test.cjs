const assert = require("node:assert/strict");
const { existsSync, readFileSync } = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const { benchmarkSource, workspacePages, workspacePaths } = require("../next/paths.cjs");

const feature = "../next/overlay/src/features/benchmarks";
const web = path.join(__dirname, "../next/.workspace/web");
const manifestFile = path.join(web, "confuse-upstream.json");

test("the launch catalog has 31 stable IDs and localized metadata", async () => {
  const { benchmarkCatalog, catalogSchema } = await import(`${feature}/catalog.mjs`);
  const { translateMessage } = await import("../next/overlay/src/confuse/i18n/messages.mjs");
  assert.equal(benchmarkCatalog.researchedOn, "2026-12-02");
  const { entries } = benchmarkCatalog;
  assert.deepEqual(entries.map((entry) => entry.id), [
    "terminal-bench", "frontiercode", "frontierswe", "deepswe", "swe-bench-pro", "swe-bench-verified",
    "osworld", "toolathlon", "tau3-banking", "agents-last-exam", "wandr", "hle-diamond", "critpt",
    "terminal-bench-science", "arc-agi-3", "gpqa-diamond", "automationbench", "gdp-pdf", "apex-agents",
    "gdpval", "mmlu-pro", "aa-omniscience", "global-mmlu-lite", "aa-lcr", "ifbench", "mmmu-pro",
    "chartography", "zerobench", "aa-intelligence-index", "vals-index", "arena-text",
  ]);
  for (const entry of entries) {
    for (const field of ["summary", "task", "metric", "usage", "comparison"]) {
      assert.match(entry[field].en, /[A-Za-z]/, `${entry.id}/${field}`);
      assert.match(entry[field]["zh-CN"], /\p{Script=Han}/u, `${entry.id}/${field}`);
    }
  }
  assert.equal(catalogSchema.safeParse({ ...benchmarkCatalog, entries: [...entries, entries[0]] }).success, false);
  const count = { one: "{count} benchmark", other: "{count} benchmarks" };
  assert.equal(translateMessage("en", count, { domain: "benchmarks", substitutions: { count: 1 } }), "1 benchmark");
  assert.equal(translateMessage("zh-CN", count, { domain: "benchmarks", substitutions: { count: 31 } }), "31 项基准");
});

test("the Chinese benchmark title is shared by the sidebar, directory and detail breadcrumb", async () => {
  const { translateMessage } = await import("../next/overlay/src/confuse/i18n/messages.mjs");
  assert.equal(translateMessage("zh-CN", "Benchmark Discovery"), "基准");
  assert.equal(translateMessage("zh-CN", "Benchmark Discovery", { domain: "shell" }), "基准");
  assert.equal(translateMessage("zh-CN", "Benchmark Discovery", { domain: "benchmarks" }), "基准");
  assert.equal(translateMessage("zh-CN", "Back to benchmarks", { domain: "benchmarks" }), "返回基准列表");
  assert.equal(translateMessage("zh-CN", "Search benchmarks", { domain: "benchmarks" }), "搜索基准");
  assert.equal(translateMessage("en", "Benchmark Discovery", { domain: "benchmarks" }), "Benchmark Discovery");
});

test("search, combined filters and URL state preserve the selected results", async () => {
  const { benchmarkCatalog } = await import(`${feature}/catalog.mjs`);
  const { benchmarkHref, filterBenchmarks, readBenchmarkQuery } = await import(`${feature}/state.mjs`);
  const favorites = new Set(["terminal-bench", "swe-bench-verified", "osworld"]);
  const ids = (query) => filterBenchmarks(benchmarkCatalog.entries, readBenchmarkQuery(query), favorites).map(({ id }) => id);

  assert.deepEqual(ids({ q: "TERMINAL–BENCH 4.1" }), ["terminal-bench"]);
  assert.deepEqual(ids({ q: "电脑操作" }), ["osworld"]);
  assert.deepEqual(ids({ q: "datacurve" }), ["deepswe"]);
  assert.deepEqual(ids({ q: "Tau3" }), ["tau3-banking"]);
  assert.deepEqual(ids({ q: "Public Gold split" }), ["gdpval"]);
  assert.deepEqual(ids({ q: "公开 Gold 集" }), ["gdpval"]);
  assert(ids({ q: "Public split" }).includes("swe-bench-pro"));
  assert(ids({ q: "公开集" }).includes("swe-bench-pro"));
  assert.equal(ids({ kind: "index", capability: "coding" }).length, 0);
  assert.deepEqual(ids({ kind: "index", sort: "name" }), ["aa-intelligence-index", "vals-index"]);
  assert.deepEqual(ids({ capability: ["coding", "agents"], status: "current", view: "favorites" }), ["terminal-bench", "osworld"]);
  assert.deepEqual(ids({}).slice(-4), ["swe-bench-verified", "gpqa-diamond", "gdpval", "mmlu-pro"]);

  const state = readBenchmarkQuery({ q: "A & B", capability: ["agents", "coding", "agents", "irrelevant"],
    sort: "name", view: "favorites", status: "current", kind: "benchmark", unrelated: "unused" });
  const detail = benchmarkHref("a project", state, "osworld");
  assert.equal(detail, "/project/a%20project/benchmarks/osworld?q=A+%26+B&capability=coding&capability=agents&kind=benchmark&status=current&sort=name&view=favorites");
  assert.equal(benchmarkHref("local", readBenchmarkQuery({ capability: "bad", q: ["a", "b"] })), "/project/local/benchmarks");
});

test("favorites persist without project scope and keep the last saved state on a write failure", async () => {
  const { createBenchmarkFavorites, favoritesStorageKey } = await import(`${feature}/state.mjs`);
  let stored = null;
  const storage = {
    getItem(key) { assert.equal(key, favoritesStorageKey); return stored; },
    setItem(key, value) { assert.equal(key, favoritesStorageKey); stored = value; },
  };
  const first = createBenchmarkFavorites(() => storage);
  assert.strictEqual(first.getSnapshot(), first.getSnapshot());
  let changes = 0;
  const unsubscribe = first.subscribe(() => { changes += 1; });
  first.toggle("terminal-bench");
  const restarted = createBenchmarkFavorites(() => storage);
  assert.deepEqual(restarted.getSnapshot(), new Set(["terminal-bench"]));

  const write = storage.setItem;
  storage.setItem = () => { throw Error("Quota exceeded"); };
  assert.throws(() => first.toggle("terminal-bench"), /quota/i);
  assert.deepEqual(first.getSnapshot(), new Set(["terminal-bench"]));
  assert.equal(changes, 1);
  storage.setItem = write;

  first.toggle("terminal-bench");
  assert.equal(restarted.getSnapshot().size, 0);
  unsubscribe();
  stored = "invalid JSON";
  assert.equal(first.getSnapshot().size, 0);
  first.toggle("frontiercode");
  assert.equal(changes, 2);
  assert.deepEqual(JSON.parse(stored), ["frontiercode"]);
});

test("the desktop entry and source allowlists accept only registered routes and catalog links", async () => {
  const { benchmarkPages } = await import("../next/source.mjs");
  const catalog = {
    entries: { "project/[projectId]/index.tsx": "upstream" },
    desktopEntries: Object.fromEntries(benchmarkPages.map((entry) => [entry, "overlay"])),
    publicAssets: [],
    benchmarkSources: { sample: ["https://example.test/paper?q=1#abstract", "file:///tmp/untrusted", "https://user@example.test"] },
  };
  const paths = workspacePaths(catalog, "build");
  assert.deepEqual(workspacePages(catalog), [...Object.keys(catalog.entries), ...benchmarkPages]);
  assert(paths.page("/project/local/benchmarks"));
  assert(paths.page("/project/local/benchmarks/osworld"));
  assert(paths.render("/_next/data/build/project/local/benchmarks/osworld.json"));
  assert(!paths.page("/project/local/benchmarks/two%2fparts"));
  assert(!paths.page("/project/local/benchmarks/osworld/extra"));
  assert.equal(benchmarkSource(catalog, { benchmarkId: "sample", sourceIndex: 0, url: "https://untrusted.test" }),
    "https://example.test/paper?q=1#abstract");
  for (const [benchmarkId, sourceIndex] of [["sample", 1], ["sample", 2], ["sample", 3], ["sample", "0"], ["sample", -1], ["sample", 0.5], ["constructor", 0], ["missing", 0]]) {
    assert.equal(benchmarkSource(catalog, { benchmarkId, sourceIndex }), null);
  }
  assert.equal(benchmarkSource(catalog, { url: "https://example.test" }), null);
});

test("staged benchmark routes and strings are covered by the production manifests", { skip: !existsSync(manifestFile) }, async () => {
  const { benchmarkCatalog } = await import(`${feature}/catalog.mjs`);
  const { benchmarkPages } = await import("../next/source.mjs");
  const { catalogs, legacyCatalog } = await import("../next/overlay/src/confuse/i18n/catalog.mjs");
  const { collectRouteCoverage, evaluateRouteCoverage } = await import("../next/localization/route-coverage.mjs");
  const manifest = JSON.parse(readFileSync(manifestFile, "utf8"));
  const routes = collectRouteCoverage(web);
  const ownedFiles = routes.files.filter(({ owners }) => owners.includes("benchmarks"));
  assert.deepEqual(Object.keys(manifest.desktopEntries), benchmarkPages);
  for (const route of benchmarkPages) {
    assert.equal(Object.hasOwn(manifest.entries, route), false);
    assert(routes.routes[route].some((file) => file.startsWith("features/benchmarks/")));
  }
  assert.deepEqual(manifest.benchmarkSources, Object.fromEntries(benchmarkCatalog.entries.map(({ id, sources }) => [id, sources.map(({ url }) => url)])));
  const result = evaluateRouteCoverage({ files: ownedFiles }, { catalogs, legacy: legacyCatalog });
  assert.deepEqual(result.errors, []);
  assert.deepEqual(result.unreviewed, []);
  assert.deepEqual(result.dynamicCalls, []);
});
