// Check the desktop RPC surface against Confuse 370585468 without a Git checkout.
// Run with --write after reviewing ownership changes. Updating the baseline is separate.
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";

const file = (path) => new URL("../" + path, import.meta.url);
const read = (path) => readFileSync(file(path), "utf8").replaceAll("\r\n", "\n");
const report = "docs/procedure-owners.tsv";
const raw = read("desktop/next/procedures.json");
const procedures = Object.entries(JSON.parse(raw));
const baseline = "190b60a0725ed3472189d41058cd57f0cd5cfc24aa406bbe407441d76ccb2f3d";

// Include the complete descriptors. Four methods carry additional map serialization metadata.
if (procedures.length !== 417 || createHash("sha256").update(raw).digest("hex") !== baseline) {
  throw new Error("desktop/next/procedures.json differs from the 417 procedures at 370585468");
}

// Default handler by namespace. Keep static compatibility responses in the adapter.
const owners = {
  TableViewPresets: "observability/views",
  aiGateway: "gateway/mod",
  annotationQueueItems: "annotation",
  annotationQueues: "annotation",
  automations: "langfuse/mod",
  backgroundMigrations: "langfuse/mod",
  batchAction: "batch_actions",
  batchExport: "exports/mod",
  comments: "comments",
  dashboard: "dashboard/mod",
  dashboardWidgets: "dashboard/mod",
  datasets: "datasets/mod",
  defaultLlmModel: "evaluation/judge",
  evals: "langfuse/legacy_evaluators",
  evalsV2: "evaluation/catalog",
  events: "observability/tracing",
  experiments: "experiments/mod",
  llmApiKey: "providers/connections",
  llmSchemas: "playground",
  llmTools: "playground",
  media: "media",
  models: "providers/pricing",
  monitors: "monitors",
  observations: "observability/tracing",
  organizationLlmApiKey: "providers/connections",
  organizationModels: "providers/pricing",
  organizations: "dashboard/mod",
  projectApiKeys: "projects/mod",
  projects: "projects/mod",
  prompts: "prompts/mod",
  public: "langfuse/mod",
  scoreAnalytics: "scores/analytics",
  scoreConfigs: "scores/mod",
  scores: "scores/mod",
  sessionViews: "observability/session_views",
  sessions: "observability/sessions",
  skills: "skills/workspace",
  table: "batch_actions",
  topics: "topics/maps",
  traces: "observability/tracing",
  users: "observability/users",
  userAccount: "projects/mod",
  webCallouts: "langfuse/mod",
};

const overrides = {
  "batchAction.addToDataset.create": "datasets/batch",
  "batchAction.runEvaluation.create": "evaluation/rules",
  "datasets.countChangesSinceVersion": "datasets/history",
  "datasets.itemByIdAtVersion": "datasets/history",
  "datasets.itemVersionHistory": "datasets/history",
  "datasets.listDatasetVersions": "datasets/history",
  "evals.codeEvalCapabilities": "langfuse/mod",
  "evals.globalJobConfigs": "evaluation/rules",
  "evalsV2.activationCostEstimates": "evaluation/runs",
  "evalsV2.costByEvaluatorIds": "evaluation/runs",
  "evalsV2.executionSummaries": "evaluation/runs",
  "evalsV2.rules.costByRuleIds": "evaluation/runs",
  "evalsV2.rules.suggestName": "langfuse/evaluation_rules",
  "evalsV2.suggestDescription": "evaluation/judge",
  "evalsV2.suggestName": "evaluation/judge",
  "evalsV2.test": "evaluation/runs",
  "experiments.batchIO": "experiments/items",
  "experiments.items": "experiments/items",
  "experiments.itemsCount": "experiments/items",
  "prompts.versionMetrics": "prompts/metrics",
  "topics.modelSettings": "topics/setup",
};

// These subrouters list exact names in their Rust dispatch tables. Read their
// arms to catch ownership changes even if the public RPC name stays the same.
const subrouters = {
  aiGateway: ["gateway/connections", "gateway/budgets"],
  datasets: ["datasets/media", "experiments/mod"],
  topics: ["topics/setup"],
};
const sources = new Map();
function source(module) {
  const path = "src/" + module + ".rs";
  if (!sources.has(path)) sources.set(path, read(path).split("#[cfg(test)]")[0]);
  return sources.get(path);
}

function owner(name) {
  const namespace = name.split(".")[0];
  if (overrides[name]) return overrides[name];
  if (name.startsWith("evalsV2.rules.")) return "evaluation/rules";
  const matches = (subrouters[namespace] ?? []).filter((module) =>
    source(module).includes(JSON.stringify(name)),
  );
  if (matches.length > 1) throw new Error("Ambiguous handlers for " + name);
  return matches[0] ?? owners[namespace];
}

// A few routers parse the suffix or handle a default branch without a name literal.
// The desktop dispatch test also exercises these branches against the compiled code.
const implicit = new Set([
  "users.byId", "users.byIdFromEvents", "scoreAnalytics.getScoreComparisonAnalytics",
  "llmSchemas.update", "llmTools.update",
]);
function checkDispatch(name, module) {
  const code = source(module);
  const [namespace, action, rule] = name.split(".");
  if (implicit.has(name)) return;
  if (["providers/pricing", "providers/connections", "playground"].includes(module)) {
    if (code.includes(JSON.stringify(action))) return;
  } else if (namespace === "evalsV2" || namespace === "defaultLlmModel") {
    const adapter = rule ? "langfuse/evaluation_rules" : "langfuse/evaluators";
    if (source(adapter).includes(JSON.stringify(rule ?? name))) return;
  } else {
    // Look in the owner's module, its parent router or an exact top-level arm.
    if ([module, owners[namespace], "langfuse/mod"].some((candidate) =>
      source(candidate).includes(JSON.stringify(name)))) return;
  }
  throw new Error("No dispatch entry for " + name + " in " + module);
}

const modules = new Set();
const rows = procedures.map(([name, [kind, scope, output]]) => {
  const module = owner(name);
  if (!module) throw new Error("Missing owner for " + name);
  modules.add(module);
  checkDispatch(name, module);
  return ["src/" + module + ".rs", name, kind, scope, JSON.stringify(output ?? null)].join("\t");
});
const expected = ["owner\tprocedure\tkind\tscope\toutput", ...rows.sort(), ""].join("\n");
if (process.argv[2] === "--write") {
  writeFileSync(file(report), expected);
} else if (read(report) !== expected) {
  throw new Error(report + " is stale. Review dispatch and run node scripts/check-procedures.mjs --write");
}
console.log(`Verified ${procedures.length} procedure contracts across ${modules.size} backend modules.`);
