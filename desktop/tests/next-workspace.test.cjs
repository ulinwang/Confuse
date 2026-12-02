const assert = require("node:assert/strict");
const test = require("node:test");
const { appUrl, workspacePaths } = require("../next/paths.cjs");
const { workspaceApi } = require("../next/rpc.cjs");

test("the workspace language follows a supported system preference and falls back to English", async () => {
  const { isWorkspaceLanguage, systemLanguage } = await import("../next/overlay/src/confuse/locale.mjs");

  assert.equal(systemLanguage(["zh-Hans-CN", "en-US"]), "zh-CN");
  assert.equal(systemLanguage(["fr-FR", "zh-TW", "en-US"]), "zh-CN");
  assert.equal(systemLanguage(["en-GB", "zh-CN"]), "en");
  assert.equal(systemLanguage(["invalid locale", "ja-JP"]), "en");
  assert.equal(systemLanguage([]), "en");
  assert.equal(isWorkspaceLanguage("zh-CN"), true);
  assert.equal(isWorkspaceLanguage("en"), true);
  assert.equal(isWorkspaceLanguage("fr-FR"), false);
  assert.equal(isWorkspaceLanguage(null), false);
});

test("the workspace proxy admits pinned pages, assets and build data only", () => {
  const routes = workspacePaths({
    entries: {
      "_app.tsx": "hash",
      "project/[projectId]/index.tsx": "hash",
      "project/[projectId]/prompts/[[...folder]].tsx": "hash",
      "project/[projectId]/sessions/[sessionId].tsx": "hash",
    },
    publicAssets: ["fonts/IBMPlexMono-Regular.woff2"],
  }, "test-build");

  assert(routes.page("/project/local"));
  assert(routes.page("/project/local/prompts/folder/nested"));
  assert(routes.page("/project/local/prompts/folder%2Fnested"));
  for (const id of [
    "kimi-code:sessions/wm_fixture/session_fixture",
    "https://ci.example.org/builds/42",
    "builds//42/",
    "runs/./build-42",
    "runs/../build-42",
  ]) {
    const session = "/project/local/sessions/" + encodeURIComponent(id);
    assert(routes.page(session), session);
    assert(routes.render("/_next/data/test-build" + session + ".json"), session);
  }
  assert(routes.render("/_next/data/test-build/project/local/prompts/folder%2Fnested.json"));
  assert(routes.render("/fonts/IBMPlexMono-Regular.woff2"));
  assert(routes.render("/_next/static/chunks/pages/project/%5BprojectId%5D/index.js"));
  assert(routes.render("/_next/data/test-build/project/local.json"));
  for (const rejected of [
    "/api/auth/session",
    "/_app",
    "/project/local/private",
    "/project/%2e%2e",
    "/project/local/prompts/%2fetc",
    "/project/local/sessions/session//other",
    "/project/local/sessions/runs/./build-42",
    "/project/local/sessions/runs%2F.%2Fbuild-42/extra",
    "/project/local/sessions/%2e%2e",
    "/project/local/sessions/session%5cother",
    "/project/local/sessions/session%00other",
    "/project/local/prompts/folder%2f%2fother",
    "/project/local/prompts/folder%2f..%2fetc",
    "/project%2flocal/prompts/a",
    "/_next/data/unknown/project/local.json",
    "/_next/data/test-build/project/local/sessions/%2e%2e.json",
    "/_next/data/test-build/project/local/sessions/runs%2F.%2Fbuild-42/extra.json",
    "/_next/static/%2e%2e/BUILD_ID",
    "/fonts/missing.woff2",
  ]) assert.equal(routes.render(rejected), false, rejected);
  assert.equal(appUrl("confuse-ui://other/project/local"), null);
  assert.equal(appUrl("confuse-ui://workspace@other/project/local"), null);
});

test("the local account session can refresh after a display name update", async () => {
  const handle = workspaceApi({
    async request(channel) {
      assert.equal(channel, "langfuse.session");
      return { displayName: "QA local account", projects: [] };
    },
  }, { project: [], organization: [] });
  const csrf = new URL("confuse-ui://workspace/api/auth/csrf");
  const session = new URL("confuse-ui://workspace/api/auth/session");
  const { csrfToken } = await (await handle(new Request(csrf), csrf)).json();
  function refresh(token) {
    return handle(new Request(session, { method: "POST", body: JSON.stringify({ csrfToken: token }) }), session);
  }
  assert.equal((await refresh("invalid")).status, 403);
  assert.equal((await (await refresh(csrfToken)).json()).user.name, "QA local account");
});

test("tRPC keeps query dates and refuses mutations over GET or a foreign origin", async () => {
  const calls = [];
  const handle = workspaceApi({
    async request(channel, value) {
      calls.push({ channel, value });
      return { data: { timestamp: "2026-11-25T01:00:00.000Z" }, dates: ["timestamp"] };
    },
  }, { project: [], organization: [] });

  function request(procedure, input, options) {
    const url = new URL("confuse-ui://workspace/api/trpc/" + procedure);
    if (input) url.searchParams.set("input", JSON.stringify({ json: input }));
    return handle(new Request(url, options), url);
  }

  const time = await request("traces.byId", { projectId: "local", traceId: "demo" });
  assert.equal(time.status, 200);
  assert.deepEqual((await time.json()).result.data.meta.values, { timestamp: ["Date"] });
  assert.deepEqual(calls, [
    { channel: "langfuse.request", value: { procedure: "traces.byId", input: { projectId: "local", traceId: "demo" } } },
  ]);
  assert.equal((await request("traces.deleteMany", { projectId: "local", traceIds: ["demo"] })).status, 405);
  assert.equal((await request("traces.byId", { traceId: "demo" })).status, 400);
  assert.equal((await request("traces.byId", { projectId: "local" }, { headers: { origin: "https://example.test" } })).status, 403);
  assert.equal((await request("unknown.method", { projectId: "local" })).status, 501);
  assert.equal(calls.length, 1);
  const nested = await request("evalsV2.rules.listForExperimentDataset", { projectId: "local", datasetId: "fixture" });
  assert.equal(nested.status, 200);
  assert.equal(calls[1].value.procedure, "evalsV2.rules.listForExperimentDataset");
  assert.equal((await request("evalsV2.private.unregistered", { projectId: "local" })).status, 501);
  assert.equal(calls.length, 2);
  assert.equal((await request("events.topicsTranscriptByTraceId", { projectId: "local", traceId: "fixture" })).status, 200);
  assert.equal((await request("scores.upsertCorrection", { projectId: "local" })).status, 405);
  assert.equal((await request("scores.upsertCorrection", null, {
    method: "POST",
    body: JSON.stringify({ json: { projectId: "local", traceId: "fixture", value: "corrected" } }),
  })).status, 200);
  assert.equal(calls[3].value.procedure, "scores.upsertCorrection");
});

test("prompt history retains both its comment-count Map and version dates", async () => {
  const data = {
    promptVersions: [{ id: "v1", createdAt: "2026-11-25T01:00:00.000Z" }],
    commentCounts: [["v1", 2]],
  };
  const handle = workspaceApi({ async request() {
    return { data, dates: ["promptVersions.0.createdAt"] };
  } }, {});
  const url = new URL("confuse-ui://workspace/api/trpc/prompts.allVersions");
  url.searchParams.set("input", JSON.stringify({ json: { projectId: "local", name: "fixture" } }));
  const response = await handle(new Request(url), url);
  assert.equal(response.status, 200);
  assert.deepEqual((await response.json()).result.data, {
    json: data,
    meta: { v: 1, values: { "promptVersions.0.createdAt": ["Date"], commentCounts: ["map"] } },
  });
});

test("session cost annotations use the upstream Decimal transformer alongside dates", async () => {
  const data = [{ inputCost: "0.125", outputCost: "0", totalCost: "0.125", minTimestamp: "2026-11-25T01:00:00.000Z" }];
  const handle = workspaceApi({ async request() {
    return { data, dates: ["0.minTimestamp"], decimals: ["0.inputCost", "0.outputCost", "0.totalCost"] };
  } }, {});
  const url = new URL("confuse-ui://workspace/api/trpc/sessions.metricsFromEvents");
  url.searchParams.set("input", JSON.stringify({ json: { projectId: "local", sessionIds: ["fixture"] } }));
  const response = await handle(new Request(url), url);
  assert.equal(response.status, 200);
  assert.deepEqual((await response.json()).result.data, {
    json: data,
    meta: { v: 1, values: {
      "0.minTimestamp": ["Date"],
      "0.inputCost": [["custom", "decimal.js"]],
      "0.outputCost": [["custom", "decimal.js"]],
      "0.totalCost": [["custom", "decimal.js"]],
    } },
  });
});
