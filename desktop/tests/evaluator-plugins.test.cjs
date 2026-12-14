const assert = require("node:assert/strict");
const { existsSync, readFileSync } = require("node:fs");
const { stripTypeScriptTypes } = require("node:module");
const path = require("node:path");
const test = require("node:test");
const { backend, shell } = require("../channels.cjs");
const { workspaceApi } = require("../next/rpc.cjs");
const messages = require("../next/overlay/src/confuse/messages.zh-CN.json");
const plugins = path.join(__dirname, "../next/overlay/src/confuse/plugins");
const staged = path.join(__dirname, "../next/.workspace/web/src/features/evals/v2");
const read = (dir, file) => readFileSync(path.join(dir, file), "utf8");
const asModule = (source) => "data:text/javascript;base64," + Buffer.from(stripTypeScriptTypes(source)).toString("base64");
const definitionModule = asModule(read(plugins, "definition.ts"));

const pkg = { id: "sample.vendor", version: "1.0.0", digest: "a".repeat(64), enabled: true };
const evaluator = {
  id: "length", mode: "offline",
  fields: [
    { key: "required", type: "string", required: true },
    { key: "threshold", type: "number", default: 0 },
    { key: "strict", type: "boolean", required: true, default: false },
    { key: "units", type: "enum", options: ["words", "letters"], default: "words" },
  ],
};

test("plugin installation stays behind a native file picker and private operations do not enter tRPC", async () => {
  assert.equal(shell.has("desktop.pick-plugin"), true);
  assert.equal(backend.has("plugins.install"), false);
  assert.deepEqual([...backend].filter((channel) => channel.startsWith("plugins.")).sort(), [
    "plugins.authorize", "plugins.disable", "plugins.enable", "plugins.list", "plugins.revoke", "plugins.uninstall",
  ]);
  let invoked = false;
  const handle = workspaceApi({ request() { invoked = true; } }, {});
  for (const method of ["plugins.install", "plugins.enable", "plugins.list"]) {
    const url = new URL("confuse-ui://workspace/api/trpc/" + method);
    const response = await handle(new Request(url, {
      method: "POST", body: JSON.stringify({ json: { project: "local", path: "/invalid" } }),
    }), url);
    assert.equal(response.status, 501);
  }
  assert.equal(invoked, false);
});

test("plugin configuration respects typed defaults and explicit version changes", async () => {
  const { selectPlugin, isConfigured, pluginKey, pluginDefinition } = await import(definitionModule);
  const first = selectPlugin(pkg, evaluator);
  assert.deepEqual(first.config, { threshold: 0, strict: false, units: "words" });
  assert.equal(isConfigured(evaluator, first.config), false);
  first.config.required = "value";
  first.config.threshold = 3;
  assert(isConfigured(evaluator, first.config));
  for (const invalid of [{ threshold: Infinity }, { threshold: "3" }, { units: "bytes" }, { required: "  " }, { strict: 0 }]) {
    assert.equal(isConfigured(evaluator, { ...first.config, ...invalid }), false);
  }
  const newer = { ...pkg, version: "2.0.0", digest: "b".repeat(64) };
  const migrated = selectPlugin(newer, {
    ...evaluator, fields: [evaluator.fields[1], { key: "units", type: "enum", options: ["bytes"], default: "bytes" }],
  }, first);
  assert.deepEqual(migrated.config, { threshold: 3, units: "bytes" });
  assert.deepEqual(selectPlugin(newer, { ...evaluator, id: "different" }, first).config, { threshold: 0, strict: false, units: "words" });
  assert.notEqual(pluginKey(first.plugin), pluginKey(migrated.plugin));
  assert.notEqual(pluginKey(first.plugin), pluginKey({ ...first.plugin, digest: newer.digest }));
  assert.deepEqual(pluginDefinition({ ...first, version: 99, id: "version-row", model: "old" }), first);
});

test("same-model connections, endpoints and authorization generations have distinct test identities", async () => {
  const { pluginTestAccess } = await import(definitionModule);
  const a = { id: "A", model: "shared", fingerprint: "a" };
  const b = { id: "B", model: "shared", fingerprint: "b" };
  const grant = { connectionId: a.id, model: a.model, generation: "first", valid: true };
  const access = (authorization, connections = [a, b]) =>
    pluginTestAccess({ ...evaluator, mode: "model", authorization }, connections);
  assert.equal(pluginTestAccess(evaluator, []), "offline");
  assert.equal(access(null), undefined);
  assert.equal(access({ ...grant, valid: false }), undefined);
  assert.equal(access(grant, [b]), undefined);
  const initial = access(grant);
  assert.ok(initial);
  assert.equal(initial, access({ ...grant }, [b, { ...a }]));
  assert.notEqual(initial, access({ ...grant, connectionId: b.id }));
  assert.notEqual(initial, access(grant, [{ ...a, fingerprint: "replacement" }]));
  assert.notEqual(initial, access({ ...grant, generation: "reissued" }));
});

test("the default test selector skips plugin executions and picks the latest business sample",
  { skip: !existsSync(path.join(staged, "constants/experimentAndEvalFilters.ts")) }, async () => {
    const shared = asModule(`
      export const LangfuseInternalTraceEnvironment = { CodeEval: "langfuse-code-eval", LLMJudge: "langfuse-llm-as-a-judge" };
      export const PUBLIC_INTERNAL_EVAL_ENVIRONMENTS = [];
    `);
    const constants = asModule(read(staged, "constants/experimentAndEvalFilters.ts").replace("@langfuse/shared", shared));
    const components = "components/Evaluators/Testing/components/";
    const filters = read(staged, components + "SampleObservationSelectorBase/fns/buildSampleQueryFilters.ts")
      .replace("@/src/features/evals/v2/constants/experimentAndEvalFilters", constants);
    const { buildSampleQueryFilters, removeInternalEvaluationEnvironmentOptions } = await import(asModule(filters));
    const selector = read(staged, components + "EvaluatorSampleObservationSelector/EvaluatorSampleObservationSelector.tsx");
    const { resolveSelection } = await import(asModule(selector.slice(
      selector.indexOf("export const resolveSelection"), selector.indexOf("export function EvaluatorSampleObservationSelector"),
    )));
    const samples = [
      { id: "plugin", environment: "confuse-plugin-eval" },
      { id: "judge", environment: "langfuse-llm-as-a-judge" },
      { id: "sdk", environment: "production" },
    ];
    const exclude = buildSampleQueryFilters([]).find((f) => f.column === "environment" && f.operator === "none of");
    const visible = samples.filter((row) => !exclude.value.includes(row.environment));
    assert.equal(resolveSelection(visible, null).id, "sdk");
    const options = samples.map(({ environment }) => ({ value: environment }));
    assert.deepEqual(removeInternalEvaluationEnvironmentOptions({ environment: options }).environment, [{ value: "production" }]);
  });

test("View traces preserves the rule and root filters and includes plugin runs alongside built-ins",
  { skip: !existsSync(path.join(staged, "fns/rules/ruleExecutionsUrl.ts")) }, async () => {
    const source = read(staged, "fns/rules/ruleExecutionsUrl.ts");
    const encoding = read(staged, "../../../../../packages/shared/src/features/filters/filterQueryEncoding.ts");
    const helpers = encoding.slice(encoding.indexOf("const encodeDelimitedArray"), encoding.indexOf("export function decodeFiltersGeneric"));
    const shared = asModule(helpers + '\nexport const LangfuseInternalTraceEnvironment = { CodeEval: "langfuse-code-eval", LLMJudge: "langfuse-llm-as-a-judge" };');
    const { ruleExecutionsUrl } = await import(asModule(source.replace("@langfuse/shared", shared)));
    const url = new URL(ruleExecutionsUrl("my project", "rule-1"), "https://localhost");
    assert.equal(url.pathname, "/project/my%20project/traces");
    assert.deepEqual(decodeURIComponent(url.searchParams.get("filter")).split(","), [
      "ruleId;stringOptions;;any of;rule-1",
      "environment;stringOptions;;any of;langfuse-code-eval|langfuse-llm-as-a-judge|confuse-plugin-eval",
      "isRootObservation;boolean;;=;true",
    ]);
  });

test("model approval binds the selected connection snapshot and refuses silent replacements", async () => {
  const { pendingGrant } = await import(definitionModule);
  const selected = { id: "local", name: "Review", model: "example", fingerprint: "1".repeat(64) };
  const refreshed = { ...selected, fingerprint: "2".repeat(64) };
  assert.deepEqual(pendingGrant(selected, [selected]), { connectionId: selected.id, fingerprint: selected.fingerprint });
  assert.equal(pendingGrant(selected, [refreshed]), null);
  assert.equal(pendingGrant(selected, []), null);
  assert.equal(pendingGrant(undefined, [selected]), null);
  assert.equal(pendingGrant({ id: selected.id }, [selected]), null);
  assert.deepEqual(pendingGrant(refreshed, [refreshed]), { connectionId: refreshed.id, fingerprint: refreshed.fingerprint });
});

test("a grant switch clears test results and pricing and ignores late success and error after switching back",
  { skip: !existsSync(path.join(staged, "pages/EvaluatorSetupPage.tsx")) }, async () => {
    const setup = read(staged, "pages/EvaluatorSetupPage.tsx");
    const section = (start, end) => setup.slice(setup.indexOf(start), setup.indexOf(end, setup.indexOf(start)));
    // Run the staged mutation handlers and store subscription against an in-memory test panel.
    const { panel, run, switchAccess, testEvaluator } = await import(asModule(`
      export const panel = { result: null, cost: null, completed: false, open: false };
      const setTestResult = value => panel.result = value;
      const setLastTestRunCostUsd = value => panel.cost = value;
      const setHasCompletedTestCall = value => panel.completed = value;
      const setRawResultOpen = value => panel.open = value;
      const useRef = current => ({ current }), useEffect = fn => fn();
      const api = { evalsV2: { test: { useMutation: callbacks => ({
        ...callbacks, mutate(input) { this.input = input; }, reset() { this.input = null; },
      }) } } };
      const onboardingAnalytics = null, trpcErrorToast = () => { throw Error("stale toast"); };
      let state = { type: "PLUGIN", pluginTestAccess: "A", pluginModel: "same" }, notify;
      const evaluatorSetupStore = { subscribe(fn) { notify = fn; return () => {}; } };
      export const switchAccess = pluginTestAccess => {
        const previous = state;
        state = { ...state, pluginTestAccess };
        notify(state, previous);
      };
      ${section("const activeTest =", "const suggestName =")}
      ${section("const resetTestState =", "const openSampleTrace =")}
      export { testEvaluator };
      export function run() {
        const projectId = "p", evaluatorId = "e", definition = { type: "PLUGIN" };
        const isTraceTest = false, selectedObservation = { id: "o", traceId: "t" };
        ${section("const request = {\n      projectId,\n      evaluatorId,\n      definition,", "\n  };")}
        return testEvaluator.input;
      }
    `));
    const first = run();
    const result = { executionTraceId: "first", success: true, estimatedCostUsd: 2.3 };
    testEvaluator.onSuccess(result, first);
    panel.open = true;
    switchAccess("A");
    assert.deepEqual(panel, { result, cost: 2.3, completed: true, open: true });
    const late = run();
    switchAccess("B");
    assert.deepEqual(panel, { result: null, cost: null, completed: false, open: false });
    assert.equal(testEvaluator.input, null);
    switchAccess("A");
    const current = run();
    testEvaluator.onSuccess(result, late);
    testEvaluator.onError(new Error("expired"), late);
    assert.deepEqual(panel, { result: null, cost: null, completed: false, open: false });
    testEvaluator.onSuccess({ ...result, estimatedCostUsd: 0.7 }, current);
    assert.equal(panel.cost, 0.7);
    switchAccess(undefined);
    assert.equal(panel.cost, null);
  });

test("unavailable packages can be disabled but never enabled or used in an evaluator", async () => {
  const { packageToggle, pluginOptions } = await import(definitionModule);
  const available = { ...pkg, evaluators: [evaluator] };
  const damaged = { ...available, id: "broken.package", unavailable: true };
  assert.equal(packageToggle(damaged), "plugins.disable");
  assert.equal(packageToggle({ ...damaged, enabled: false }), null);
  assert.equal(packageToggle({ ...available, enabled: false }), "plugins.enable");
  assert.deepEqual(pluginOptions([damaged, available]).map((item) => item.pkg.id), [available.id]);
});

test("reauthorizing a new model enables saving without edits to the pinned configuration",
  { skip: !existsSync(path.join(staged, "pages/EvaluatorSetupPage.tsx")) }, async () => {
    const { pluginDefinition, selectPlugin } = await import(definitionModule);
    const saved = { ...selectPlugin(pkg, evaluator), model: "first" };
    const state = { type: "PLUGIN", name: "Judge", description: "", pluginDraft: pluginDefinition(saved), pluginModel: saved.model };
    const snapshot = async (file, prefix) => {
      const source = read(staged, file);
      const start = source.indexOf("JSON.stringify({", source.indexOf(prefix));
      const body = source.slice(start, source.indexOf("})", start) + 2);
      const module = await import(asModule("const prepareEvaluatorDraft = state => ({definition: state.pluginDraft}); export default state => " + body));
      return module.default;
    };
    const initial = await snapshot("pages/EvaluatorSetupPage.tsx", "const getCurrentSnapshot =");
    const current = await snapshot("components/Evaluators/EvaluatorSetupFooter/EvaluatorSetupFooter.tsx", "currentSnapshot:");
    assert.equal(initial(state), current(state));
    const updated = { ...state, pluginModel: "second" };
    assert.notEqual(initial(state), current(updated));
    assert.equal(initial(updated), current(updated));
    assert.deepEqual(JSON.parse(current(updated)).definition, pluginDefinition(saved));
    assert.equal(JSON.parse(current(updated)).definition.model, undefined);
  });

test("create, update and test pass the exact plugin reference without the TypeScript compiler", async () => {
  const { selectPlugin } = await import(definitionModule);
  const definition = selectPlugin(pkg, evaluator);
  definition.config.required = "sample";
  const calls = [];
  const handle = workspaceApi({ async request(channel, payload) {
    calls.push({ channel, payload });
    return { data: { success: true }, dates: [] };
  } }, {});
  for (const procedure of ["evalsV2.create", "evalsV2.update", "evalsV2.test"]) {
    const url = new URL("confuse-ui://workspace/api/trpc/" + procedure);
    const input = { projectId: "fixture", evaluatorId: "e1", definition };
    const response = await handle(new Request(url, { method: "POST", body: JSON.stringify({ json: input }) }), url);
    assert.equal(response.status, 200);
    assert.deepEqual(calls.at(-1), { channel: "langfuse.request", payload: { procedure, input } });
  }
});

test("all plugin form labels have Simplified Chinese messages with the same substitutions", () => {
  const placeholders = (message) => (message.match(/\{\w+\}/g) ?? []).sort();
  for (const file of ["PluginEditor.tsx", "PluginManager.tsx"]) {
    const labels = [...read(plugins, file).matchAll(/\bt\("([^"]+)"/g)];
    assert(labels.length > 5);
    for (const [, label] of labels) {
      assert(messages[label], label);
      assert.deepEqual(placeholders(messages[label]), placeholders(label), label);
    }
  }
});

test("staged gallery clones the pinned plugin, and the result panel handles multiple scores and errors",
  { skip: !existsSync(path.join(staged, "pages/EvaluatorSetupPage.tsx")) }, async () => {
    const { selectPlugin } = await import(definitionModule);
    const draft = selectPlugin(pkg, evaluator);
    const clone = await import(asModule(read(staged, "fns/templateGallery/evaluatorToEvaluatorSetupDraft.ts")
      .replace("@/src/confuse/plugins/definition", definitionModule)));
    const copied = clone.evaluatorToEvaluatorSetupDraft({
      name: "Example", type: "PLUGIN", versions: [{ ...draft, id: "v1", sourceCode: null }],
    });
    assert.deepEqual(copied.definition, draft);
    const panel = await import(asModule(read(staged, "fns/evaluatorTesting/toTestResultPanelState.ts")
      .replace("@/src/features/evals/v2/fns/evaluatorTesting/toDecisionModelResults",
        asModule("export const toDecisionModelResults = () => { throw new Error('unexpected decision model'); };"))));
    const state = (result) => panel.toTestResultPanelState({ type: "PLUGIN", isPending: false, result });
    assert.deepEqual(state({ success: true, scores: [{ name: "hit", dataType: "BOOLEAN", value: 0 }, { name: "length", value: 7 }] }).scores, [
      { name: "hit", value: "false", comment: null }, { name: "length", value: "7", comment: null },
    ]);
    assert.deepEqual(state({ success: false, error: { message: "Denied" } }), { status: "run-error", message: "Denied" });
  });

test("restoring a plugin version keeps its exact identity and config, and clears the last test",
  { skip: !existsSync(path.join(staged, "pages/EvaluatorSetupPage.tsx")) }, async () => {
    const { selectPlugin } = await import(definitionModule);
    const expected = selectPlugin(pkg, evaluator);
    expected.config.required = "测试";
    const setup = read(staged, "pages/EvaluatorSetupPage.tsx");
    const functions = setup.slice(setup.indexOf("export function getEvaluatorVersionDefinition("),
      setup.indexOf("export function EvaluatorSetupPage("));
    const { restoreEvaluatorVersion } = await import(asModule(
      'import { pluginDefinition } from "' + definitionModule + '";\n' + functions));
    let restored, resets = 0;
    const store = { getState: () => ({ actions: { applyDefinition(value) { restored = value; } } }) };
    restoreEvaluatorVersion({
      store, version: { ...expected, id: "historical", version: 4, model: "other" },
      resetTestState() { resets++; },
    });
    assert.deepEqual(restored, expected);
    assert.equal(resets, 1);
    restoreEvaluatorVersion({
      store, version: { type: "CODE", sourceCode: "function evaluate() {}" },
      resetTestState() { resets++; },
    });
    assert.deepEqual(restored, { type: "CODE", sourceCode: "function evaluate() {}", sourceCodeLanguage: "TYPESCRIPT" });
    assert.equal(resets, 2);
  });
