const assert = require("node:assert/strict");
const { existsSync, readFileSync } = require("node:fs");
const path = require("node:path");
const test = require("node:test");

const domain = "home";
const nextRoot = path.join(__dirname, "../next");
const stagedWeb = path.join(nextRoot, ".workspace/web");
const staged = existsSync(path.join(stagedWeb, "confuse-upstream.json"));

const messageFamilies = {
  "header, filters and dashboard actions": {
    Home: "首页",
    "Langfuse Home": "Langfuse 首页",
    "Trace Name": "调用链名称",
    Tags: "标记",
    User: "用户",
    Release: "发布版本",
    Version: "版本",
    "Failed to set the default Home dashboard": "设置默认首页仪表盘失败",
    "Show this dashboard on Home for everyone in this project": "将此仪表盘设为项目内所有成员的首页",
    "Set default": "设为项目默认",
    "Set as project default": "设为项目默认",
    Dashboard: "仪表盘",
    Data: "数据",
    "Edit dashboard": "编辑仪表盘",
    "Edit this dashboard in Dashboards": "在仪表盘中编辑",
    "Configure Tracing": "配置调用链追踪",
    "Configure tracing": "配置调用链追踪",
  },
  "trace bar list": {
    Traces: "调用链",
    Unknown: "未知",
    "Total traces tracked": "已跟踪的调用链总数",
    "Traces contain details about LLM applications and can be created using the SDK.": "调用链包含 LLM 应用的详细信息，可通过 SDK 创建。",
  },
  "model cost table": {
    "Model costs": "模型费用",
    Model: "模型",
    Tokens: "Token 数",
    "Total cost": "总费用",
    "Calculated multiplying the number of tokens with cost per token for each model.": "按每个模型的 Token 数量乘以每 Token 费用计算。",
  },
  "score chart and table": {
    Scores: "评分",
    "Moving average per score": "各评分的移动平均值",
    "Scores evaluate LLM quality and can be created manually or using the SDK.": "评分用于评估 LLM 质量，可手动创建，也可通过 SDK 创建。",
    Name: "名称",
    Avg: "平均值",
    "Total scores tracked": "已跟踪的评分总数",
  },
  "trace and observation time series": {
    "Traces by time": "调用链趋势",
    "Observations by time": "观测记录趋势",
    "Observations by Level": "按级别统计观测记录",
    Observations: "观测记录",
    "Traces tracked": "已跟踪的调用链",
    "Observations tracked": "已跟踪的观测记录",
  },
  "user consumption": {
    "User consumption": "用户用量",
    "Token cost": "Token 费用",
    "Count of Traces": "调用链数量",
    "Total traces": "调用链总数",
    "Consumption per user is tracked by passing their ids on traces.": "通过在调用链中传入用户 ID 来跟踪每位用户的用量。",
  },
  "model usage and model selector": {
    "Model Usage": "模型用量",
    "Cost by model": "按模型统计费用",
    "Cost by type": "按类型统计费用",
    "Usage by model": "按模型统计用量",
    "Usage by type": "按类型统计用量",
    Cost: "费用",
    Units: "用量",
    Models: "模型",
    "Select models": "选择模型",
    "Search models...": "搜索模型…",
    "No model found.": "未找到模型。",
    "Select All": "全选",
    none: "无",
  },
  "generation latency": {
    "Model latencies": "模型延迟",
    "Latencies (seconds) per LLM generation": "每次 LLM 生成的延迟（秒）",
    Latency: "延迟",
    "50th Percentile": "第 50 百分位",
    "75th Percentile": "第 75 百分位",
    "90th Percentile": "第 90 百分位",
    "95th Percentile": "第 95 百分位",
    "99th Percentile": "第 99 百分位",
  },
  "latency tables": {
    "Root observation latency percentiles": "根观测记录延迟百分位数",
    "Trace latency percentiles": "调用链延迟百分位数",
    "Generation latency percentiles": "生成延迟百分位数",
    "Observation latency percentiles": "观测记录延迟百分位数",
    "Generation Name": "生成名称",
    Observation: "观测记录",
  },
  "preset registry metadata": {
    "Model Costs": "模型费用",
    "Traces & Observations over time": "调用链与观测记录趋势",
    "User Consumption": "用户用量",
    "Scores over time": "评分趋势",
    "Trace Latency Percentiles": "调用链延迟百分位数",
    "Root Observation Latency Percentiles": "根观测记录延迟百分位数",
    "Generation Latency Percentiles": "生成延迟百分位数",
    "Observation Latency Percentiles": "观测记录延迟百分位数",
    "Model Latencies": "模型延迟",
    "Score Analytics": "评分分析",
    "Total traces with the top trace names": "调用链总数及主要调用链名称",
    "Cost and token usage per model": "各模型的费用与 Token 用量",
    "Score counts and averages by name": "按名称统计评分数量与平均值",
    "Traffic volume with tabbed trace/observation views": "通过标签页查看调用链与观测记录流量",
    "Cost and usage over time, by model or by type": "按模型或类型查看费用与用量趋势",
    "Token cost and trace counts per user": "各用户的 Token 费用与调用链数量",
    "p50–p99 latencies per trace name": "各调用链名称的 p50–p99 延迟",
    "p50–p99 root observation latencies per trace name": "各调用链名称对应根观测记录的 p50–p99 延迟",
    "p50–p99 latencies per generation name": "各生成名称的 p50–p99 延迟",
    "p50–p99 latencies per observation type and name": "各观测记录类型与名称的 p50–p99 延迟",
    "Latency percentiles per LLM, tabbed by percentile": "按百分位切换查看各 LLM 的延迟百分位数",
    "Per-score charts and distributions for selected scores": "所选评分的图表与分布",
  },
};

test("Home owns its route and has a complete, finite coverage manifest", async () => {
  const { localizationDomains, routeOwners } = await import("../next/localization/manifest.mjs");
  const entry = localizationDomains.find((candidate) => candidate.domain === domain);
  assert(entry);
  assert.equal(entry.coverage.pending, false);
  assert.equal(entry.coverage.status, "complete");
  assert.deepEqual(entry.coverage.dynamicKeys, []);
  assert.equal(entry.coverage.reviewedIgnores.length, 6);
  assert.deepEqual(routeOwners.filter((owner) => owner.owner === domain), [
    { route: "project/[projectId]/index.tsx", owner: domain },
  ]);
  assert.equal(typeof (await import(`../next/localization/adapters/${domain}.mjs`)).adapt, "function");
  assert(entry.coverage.notes.includes("common-owned"));
  const report = (await import("../next/localization/audit.mjs")).auditLocalization();
  assert.deepEqual(report.errors.filter((error) => error.includes(domain)), []);
  assert(!report.pendingDomains.includes(domain));
});

test("every Home card and message family has reviewed Chinese and exact English fallback", async () => {
  const { catalogs } = await import("../next/overlay/src/confuse/i18n/catalog.mjs");
  const { translateMessage } = await import("../next/overlay/src/confuse/i18n/messages.mjs");
  for (const [family, messages] of Object.entries(messageFamilies)) {
    for (const [key, chinese] of Object.entries(messages)) {
      assert.equal(translateMessage("zh-CN", key, { domain, collectMissing: false }), chinese, `${family}: ${key}`);
      assert.equal(translateMessage("en", key, { domain, collectMissing: false }), key, `${family} English: ${key}`);
    }
  }
  for (const key of Object.keys(catalogs.home)) {
    assert.equal(translateMessage("en", key, { domain, collectMissing: false }), key, `English fallback: ${key}`);
  }
});

test("Home placeholders stay balanced and arbitrary saved values are never translated", async () => {
  const { catalogs } = await import("../next/overlay/src/confuse/i18n/catalog.mjs");
  const { placeholders } = await import("../next/localization/audit.mjs");
  const { formatMessage, translateMessage } = await import("../next/overlay/src/confuse/i18n/messages.mjs");
  for (const [key, chinese] of Object.entries(catalogs.home)) {
    assert.deepEqual(placeholders(key), placeholders(chinese), key);
  }
  const customDashboard = "客服 Dashboard {raw}";
  const model = "gpt-5.1-custom";
  const userId = "用户-123";
  for (const value of [customDashboard, model, userId, "trace-01JYK"]) {
    assert.equal(translateMessage("zh-CN", value, { domain, collectMissing: false }), value);
  }
  assert.equal(formatMessage("{name}", { name: customDashboard }), customDashboard);
  const report = (await import("../next/localization/audit.mjs")).auditLocalization();
  assert(!report.errors.some((error) => error.includes("home") && error.includes("placeholder")));
});

test("Home adapter preserves custom names, IDs, model values, enums and formatter units", () => {
  const adapter = readFileSync(path.join(nextRoot, "localization/adapters/home.mjs"), "utf8");
  assert(adapter.includes('displayedDashboard?.name ?? t("Langfuse Home")'));
  assert(!adapter.includes("displayedDashboard?.name ?? t(displayedDashboard?.name)"));
  assert(!adapter.includes("t(model)"));
  assert(!adapter.includes("t(item.userId)"));
  assert(!adapter.includes("t(item.level)"));
  assert(!adapter.includes('unit={t("milliseconds")}'));
  assert(!adapter.includes('unit={t("USD")}'));
  assert(!adapter.includes("score-analytics/"));
  assert(!adapter.includes("DataCard.tsx"));
  assert(!adapter.includes("VisualizationFrame.tsx"));
});

test("memoized trace dimensions and percentile tabs react to locale-only rerenders", async () => {
  const { createLocaleHelpers } = await import("../next/overlay/src/confuse/i18n/messages.mjs");
  const adapter = readFileSync(path.join(nextRoot, "localization/adapters/home.mjs"), "utf8");
  assert(adapter.includes("[traces.data, t]"));
  assert(adapter.includes("[latencies.data, selectedModels, t]"));

  function memo(compute) {
    let dependencies;
    let value;
    return (nextDependencies) => {
      const changed = !dependencies || nextDependencies.some((dependency, index) =>
        !Object.is(dependency, dependencies[index]));
      if (changed) {
        value = compute();
        dependencies = nextDependencies;
      }
      return value;
    };
  }

  const traceData = [{ count: 1 }];
  const latencyData = [{ p50_latency: 10 }];
  const selectedModels = ["custom-model"];
  const traceDimension = memo(() => currentTranslator("Traces"));
  const percentileTabs = memo(() => [
    "50th Percentile", "75th Percentile", "90th Percentile", "95th Percentile", "99th Percentile",
  ].map((key) => currentTranslator(key)));
  let currentTranslator;

  function render(locale) {
    currentTranslator = createLocaleHelpers(locale, { domain }).t;
    return {
      dimension: traceDimension([traceData, currentTranslator]),
      tabs: percentileTabs([latencyData, selectedModels, currentTranslator]),
    };
  }

  assert.deepEqual(render("en"), {
    dimension: "Traces",
    tabs: ["50th Percentile", "75th Percentile", "90th Percentile", "95th Percentile", "99th Percentile"],
  });
  assert.deepEqual(render("zh-CN"), {
    dimension: "调用链",
    tabs: ["第 50 百分位", "第 75 百分位", "第 90 百分位", "第 95 百分位", "第 99 百分位"],
  });
  assert.deepEqual(render("en"), {
    dimension: "Traces",
    tabs: ["50th Percentile", "75th Percentile", "90th Percentile", "95th Percentile", "99th Percentile"],
  });
});

test("staged Home adaptation indexes every catalog key and keeps saved data source-identical", { skip: !staged }, async () => {
  const { catalogs } = await import("../next/overlay/src/confuse/i18n/catalog.mjs");
  const report = JSON.parse(readFileSync(path.join(stagedWeb, "confuse-localization.json"), "utf8"));
  const home = report.domains.find((candidate) => candidate.domain === domain);
  assert(home);
  for (const key of Object.keys(catalogs.home)) {
    assert(home.sourceKeys.includes(key), `Missing adapted source key: ${key}`);
  }
  const project = readFileSync(path.join(stagedWeb, "src/features/dashboard/ProjectHomePage.tsx"), "utf8");
  assert(project.includes('displayedDashboard?.name ?? t("Langfuse Home")'));
  assert(project.includes('dashboardOwner = displayedDashboard?.owner ?? "LANGFUSE"'));
  const modelUsage = readFileSync(path.join(stagedWeb, "src/features/dashboard/components/ModelUsageCard.tsx"), "utf8");
  assert(modelUsage.includes("value: model,"));
  assert(modelUsage.includes('label: model || t("none")'));
  assert(modelUsage.includes('chartUnit: "USD"'));
  assert(modelUsage.includes('chartUnit: "tokens"'));
  const history = readFileSync(path.join(stagedWeb, "src/features/dashboard/components/TracesAndObservationsTimeSeriesCard.tsx"), "utf8");
  assert(history.includes("dimension: item.level as string"));
  assert(history.includes("[traces.data, t]"));
  const users = readFileSync(path.join(stagedWeb, "src/features/dashboard/components/UserConsumptionCard.tsx"), "utf8");
  assert(users.includes("dimension: item.userId as string"));
  const latency = readFileSync(path.join(stagedWeb, "src/features/dashboard/components/GenerationLatencyCard.tsx"), "utf8");
  assert(latency.includes('unit="milliseconds"'));
  assert(latency.includes("[latencies.data, selectedModels, t]"));
  const managed = readFileSync(path.join(nextRoot, ".workspace/packages/shared/src/domain/home-dashboard.ts"), "utf8");
  assert(managed.includes('name: "Langfuse Home"'));
  assert(managed.includes("Overview of traces, costs, scores, usage, and latencies in this project. Shown on the project home page."));
  const registry = readFileSync(path.join(stagedWeb, "src/features/dashboard/components/home-preset-registry.tsx"), "utf8");
  assert.equal((registry.match(/name: \(t\) => t\("/g) ?? []).length, 13);
  assert.equal((registry.match(/description: \(t\) => t\("/g) ?? []).length, 13);
  assert(registry.includes("t: HomePresetTranslator = (message) => message"));
  assert(registry.includes("name: selected.name(t)"));
  assert(registry.includes("description: selected.description(t)"));
});

test("strict staged route coverage has zero unreviewed Home candidates or Home errors", { skip: !staged }, async () => {
  const { auditLocalization } = await import("../next/localization/audit.mjs");
  const report = auditLocalization({ requireComplete: true });
  assert(report.routeCoverage);
  assert.deepEqual(report.routeCoverage.unreviewed.filter((candidate) => candidate.owner === domain), []);
  const homeErrors = report.errors.filter((error) =>
    error.includes("(home,") ||
    error.includes("Unresolved route dynamic-key set: home/") ||
    error.includes("Stale reviewed-ignore: home/") ||
    error.includes("Invalid reviewed-ignore reason: home/") ||
    error.includes("features/dashboard/ProjectHomePage.tsx") ||
    /features\/dashboard\/components\/(?:GenerationLatencyCard|LatencyTableCard|ModelCostTableCard|ModelUsageCard|ScoresCard|ScoresTableCard|TracesAndObservationsTimeSeriesCard|TracesBarListCard|UserConsumptionCard|home-preset-registry)\.tsx/.test(error) ||
    error.includes("packages/shared/src/domain/home-dashboard.ts"));
  assert.deepEqual(homeErrors, []);
  assert(!report.pendingDomains.includes(domain));
});
