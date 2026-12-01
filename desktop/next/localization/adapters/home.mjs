export function adapt({ localeHook, replace, replaceAll }) {
  const home = "features/dashboard/ProjectHomePage.tsx";
  localeHook(home);
  replace(home, "export default function ProjectHomePage() {\n  const { readPath } = useReadPath();", "export default function ProjectHomePage() {\n  const { t } = useDesktopLocale(\"home\");\n  const { readPath } = useReadPath();");
  replaceAll(home, 'title: "Home"', 'title: t("Home")', 2);
  replace(home, 'function HomeDashboard({ readPath }: { readPath: ResolvedReadPath }) {', 'function HomeDashboard({ readPath }: { readPath: ResolvedReadPath }) {\n  const { t } = useDesktopLocale("home");');
  replace(home, 'displayedDashboard?.name ?? "Langfuse Home"', 'displayedDashboard?.name ?? t("Langfuse Home")');
  replace(home, 'name: "Trace Name"', 'name: t("Trace Name")');
  replace(home, 'name: "Tags"', 'name: t("Tags")');
  replace(home, 'name: "User"', 'name: t("User")');
  replace(home, 'name: "Release"', 'name: t("Release")');
  replace(home, 'name: "Version"', 'name: t("Version")');
  replace(home, '        "Failed to set the default Home dashboard",', '        t("Failed to set the default Home dashboard"),');
  replaceAll(home, 'title="Environment"', 'title={t("Environment")}', 2);
  replace(home, 'title="Show this dashboard on Home for everyone in this project"', 'title={t("Show this dashboard on Home for everyone in this project")}');
  replace(home, '                  Set default\n', '                  {t("Set default")}\n');
  replace(home, '                  Dashboard\n', '                  {t("Dashboard")}\n');
  replace(home, '                    Set as project default\n', '                    {t("Set as project default")}\n');
  replace(home, 'title="Edit this dashboard in Dashboards"', 'title={t("Edit this dashboard in Dashboards")}');
  replace(home, '                    Edit this dashboard in Dashboards', '                    {t("Edit this dashboard in Dashboards")}');
  replace(home, '                    Edit dashboard\n', '                    {t("Edit dashboard")}\n');
  replace(home, '<Button>Configure Tracing</Button>', '<Button>{t("Configure Tracing")}</Button>');
  replace(home, '                    Configure Tracing\n', '                    {t("Configure Tracing")}\n');
  replaceAll(home, 'Configure tracing\n', '{t("Configure tracing")}\n', 2);
  replace(home, '                  Data\n', '                  {t("Data")}\n');
  replace(home, 'label="Env"', 'label={t("Env")}');
  replace(home, 'label="Environment"', 'label={t("Environment")}');

  for (const [card, signature, title, tabs = []] of [
    ["TracesBarListCard", "}) => {", "Traces"],
    ["ScoresCard", "}) {", "Scores"],
    ["ModelCostTableCard", "}) => {", "Model costs"],
    ["UserConsumptionCard", "}) => {", "User consumption", ["Token cost", "Count of Traces"]],
    ["ModelUsageCard", "}) => {", "Model Usage", ["Cost by model", "Cost by type", "Usage by model", "Usage by type"]],
  ]) {
    const file = `features/dashboard/components/${card}.tsx`;
    localeHook(file);
    replace(file, `\n${signature}\n`, `\n${signature}\n  const { t } = useDesktopLocale("home");\n`);
    replace(file, `title="${title}"`, `title={t("${title}")}`);
    for (const tab of tabs) replace(file, `tabTitle: "${tab}"`, `tabTitle: t("${tab}")`);
  }

  const traces = "features/dashboard/components/TracesBarListCard.tsx";
  replace(traces, ': "Unknown",', ': t("Unknown"),');
  replace(traces, '                "Traces contain details about LLM applications and can be created using the SDK.",', '                t("Traces contain details about LLM applications and can be created using the SDK."),');
  replace(traces, '          description: "Total traces tracked",', '          description: t("Total traces tracked"),');
  replace(traces, '        label="Traces"', '        label={t("Traces")}');

  const modelCost = "features/dashboard/components/ModelCostTableCard.tsx";
  replace(modelCost, '        description="Calculated multiplying the number of tokens with cost per token for each model."', '        description={t("Calculated multiplying the number of tokens with cost per token for each model.")}');
  replace(modelCost, '{ id: "model", label: "Model" }', '{ id: "model", label: t("Model") }');
  replace(modelCost, '{ id: "tokens", label: "Tokens", align: "right" as const }', '{ id: "tokens", label: t("Tokens"), align: "right" as const }');
  replace(modelCost, '              description: "Total cost",', '              description: t("Total cost"),');

  const scores = "features/dashboard/components/ScoresCard.tsx";
  replace(scores, '        description="Moving average per score"', '        description={t("Moving average per score")}');
  replace(scores, '                "Scores evaluate LLM quality and can be created manually or using the SDK.",', '                t("Scores evaluate LLM quality and can be created manually or using the SDK."),');

  const scoresTable = "features/dashboard/components/ScoresTableCard.tsx";
  localeHook(scoresTable);
  replace(scoresTable, '\n}) => {\n', '\n}) => {\n  const { t } = useDesktopLocale("home");\n');
  replaceAll(scoresTable, 'title="Scores"', 'title={t("Scores")}', 2);
  replace(scoresTable, '{ id: "name", label: "Name" }', '{ id: "name", label: t("Name") }');
  replace(scoresTable, '{ id: "average", label: "Avg", align: "right" as const }', '{ id: "average", label: t("Avg"), align: "right" as const }');
  replace(scoresTable, '                "Scores evaluate LLM quality and can be created manually or using the SDK.",', '                t("Scores evaluate LLM quality and can be created manually or using the SDK."),');
  replace(scoresTable, '          description: "Total scores tracked",', '          description: t("Total scores tracked"),');

  const historyCard = "features/dashboard/components/TracesAndObservationsTimeSeriesCard.tsx";
  localeHook(historyCard);
  replace(historyCard, '\n}) => {\n', '\n}) => {\n  const { t } = useDesktopLocale("home");\n');
  replace(historyCard, '            dimension: "Traces",', '            dimension: t("Traces"),');
  replace(historyCard, '    [traces.data],', '    [traces.data, t],');
  replace(historyCard, 'title={isV2 ? "Observations by time" : "Traces by time"}', 'title={isV2 ? t("Observations by time") : t("Traces by time")}');
  replace(historyCard, 'tabTitle: "Traces"', 'tabTitle: t("Traces")');
  replaceAll(historyCard, 'tabTitle: "Observations by Level"', 'tabTitle: t("Observations by Level")');
  replaceAll(historyCard, '          metricDescription: `Observations tracked`,', '          metricDescription: "Observations tracked",', 2);
  replaceAll(historyCard, '          metricDescription: "Observations tracked",', '          metricDescription: t("Observations tracked"),', 2);
  replace(historyCard, '          metricDescription: `Traces tracked`,', '          metricDescription: t("Traces tracked"),', { allowSourceKeys: ["Traces tracked"] });
  replaceAll(historyCard, '          chartMetricLabel: "Observations",', '          chartMetricLabel: t("Observations"),', 2);
  replace(historyCard, '          chartMetricLabel: "Traces",', '          chartMetricLabel: t("Traces"),');
  replace(historyCard, '                "Traces contain details about LLM applications and can be created using the SDK.",', '                t("Traces contain details about LLM applications and can be created using the SDK."),');

  const users = "features/dashboard/components/UserConsumptionCard.tsx";
  replace(users, '?? "Unknown",', '?? t("Unknown"),');
  replace(users, '      metricDescription: "Total cost",', '      metricDescription: t("Total cost"),');
  replace(users, '      metricDescription: "Total traces",', '      metricDescription: t("Total traces"),');
  replace(users, '      chartMetricLabel: "Traces",', '      chartMetricLabel: t("Traces"),');
  replace(users, '                "Consumption per user is tracked by passing their ids on traces.",', '                t("Consumption per user is tracked by passing their ids on traces."),');

  const modelUsage = "features/dashboard/components/ModelUsageCard.tsx";
  replaceAll(modelUsage, '      metricDescription: `Cost`,', '      metricDescription: "Cost",', 2);
  replaceAll(modelUsage, '      metricDescription: "Cost",', '      metricDescription: t("Cost"),', 2);
  replaceAll(modelUsage, '      metricDescription: `Units`,', '      metricDescription: "Units",', 2);
  replaceAll(modelUsage, '      metricDescription: "Units",', '      metricDescription: t("Units"),', 2);
  replaceAll(modelUsage, '      chartMetricLabel: "Tokens",', '      chartMetricLabel: t("Tokens"),', 2);

  for (const file of [
    "features/dashboard/components/GenerationLatencyCard.tsx",
    modelUsage,
  ]) {
    replace(file, '            label: "Models",', '            label: t("Models"),');
    replace(file, '              label: model || "none",', '              label: model || t("none"),');
    replace(file, '            placeholder: "Select models",', '            placeholder: t("Select models"),');
    replace(file, '            searchPlaceholder: "Search models...",', '            searchPlaceholder: t("Search models..."),');
    replace(file, '            emptyMessage: "No model found.",', '            emptyMessage: t("No model found."),');
    replace(file, '            selectAllLabel: "Select All",', '            selectAllLabel: t("Select All"),');
  }

  const generationLatency = "features/dashboard/components/GenerationLatencyCard.tsx";
  localeHook(generationLatency);
  replace(generationLatency, '}) => {\n  const {\n    allModels,', '}) => {\n  const { t } = useDesktopLocale("home");\n  const {\n    allModels,');
  replace(generationLatency, 'tabTitle: "50th Percentile"', 'tabTitle: t("50th Percentile")');
  replace(generationLatency, 'tabTitle: "75th Percentile"', 'tabTitle: t("75th Percentile")');
  replace(generationLatency, 'tabTitle: "90th Percentile"', 'tabTitle: t("90th Percentile")');
  replace(generationLatency, 'tabTitle: "95th Percentile"', 'tabTitle: t("95th Percentile")');
  replace(generationLatency, 'tabTitle: "99th Percentile"', 'tabTitle: t("99th Percentile")');
  replace(generationLatency, '  }, [latencies.data, selectedModels]);', '  }, [latencies.data, selectedModels, t]);');
  replace(generationLatency, '        title="Model latencies"', '        title={t("Model latencies")}');
  replace(generationLatency, '        description="Latencies (seconds) per LLM generation"', '        description={t("Latencies (seconds) per LLM generation")}');
  replace(generationLatency, '        label="Latency"', '        label={t("Latency")}');

  const latencyTable = "features/dashboard/components/LatencyTableCard.tsx";
  localeHook(latencyTable);
  replace(latencyTable, 'export type LatencyTableKind = "traces" | "generations" | "observations";', 'export type LatencyTableKind = "traces" | "generations" | "observations";\ntype HomeTranslator = (message: string) => string;');
  replace(latencyTable, '    title: (metricsVersion: ViewVersion) => string;\n    nameHeader: string;', '    title: (metricsVersion: ViewVersion, t: HomeTranslator) => string;\n    nameHeader: (t: HomeTranslator) => string;');
  replace(latencyTable, '    title: (metricsVersion) =>\n      metricsVersion === "v2"\n        ? "Root observation latency percentiles"\n        : "Trace latency percentiles",\n    nameHeader: "Trace Name",', '    title: (metricsVersion, t) =>\n      metricsVersion === "v2"\n        ? t("Root observation latency percentiles")\n        : t("Trace latency percentiles"),\n    nameHeader: (t) => t("Trace Name"),');
  replace(latencyTable, '    title: () => "Generation latency percentiles",\n    nameHeader: "Generation Name",', '    title: (_metricsVersion, t) => t("Generation latency percentiles"),\n    nameHeader: (t) => t("Generation Name"),');
  replace(latencyTable, '    title: () => "Observation latency percentiles",\n    nameHeader: "Observation",', '    title: (_metricsVersion, t) => t("Observation latency percentiles"),\n    nameHeader: (t) => t("Observation"),');
  replace(latencyTable, '\n}) => {\n  const { title, nameHeader, nameField, buildQuery } =', '\n}) => {\n  const { t } = useDesktopLocale("home");\n  const { title, nameHeader, nameField, buildQuery } =');
  replace(latencyTable, '        title={title(metricsVersion)}', '        title={title(metricsVersion, t)}');
  replace(latencyTable, '{ id: "name", label: nameHeader }', '{ id: "name", label: nameHeader(t) }');

  const registry = "features/dashboard/components/home-preset-registry.tsx";
  replace(registry, 'type HomePresetMetadata = {\n  name: string;\n  description: string;\n  illustration: string;\n};', 'type HomePresetTranslator = (message: string) => string;\ntype HomePresetMetadata = {\n  name: string;\n  description: string;\n  illustration: string;\n};\ntype HomePresetDefinition = {\n  name: (t: HomePresetTranslator) => string;\n  description: (t: HomePresetTranslator) => string;\n  illustration: string;\n};');
  replace(registry, '  HomePresetMetadata & {\n    v2?: Pick<HomePresetMetadata, "name" | "description">;\n  }', '  HomePresetDefinition & {\n    v2?: Pick<HomePresetDefinition, "name" | "description">;\n  }');
  replace(registry, 'name: "Traces"', 'name: (t) => t("Traces")');
  replace(registry, 'name: "Model Costs"', 'name: (t) => t("Model Costs")');
  replace(registry, 'name: "Scores"', 'name: (t) => t("Scores")');
  replace(registry, 'name: "Traces & Observations over time"', 'name: (t) => t("Traces & Observations over time")');
  replace(registry, 'name: "Model Usage"', 'name: (t) => t("Model Usage")');
  replace(registry, 'name: "User Consumption"', 'name: (t) => t("User Consumption")');
  replace(registry, 'name: "Scores over time"', 'name: (t) => t("Scores over time")');
  replace(registry, 'name: "Trace Latency Percentiles"', 'name: (t) => t("Trace Latency Percentiles")');
  replace(registry, 'name: "Root Observation Latency Percentiles"', 'name: (t) => t("Root Observation Latency Percentiles")');
  replace(registry, 'name: "Generation Latency Percentiles"', 'name: (t) => t("Generation Latency Percentiles")');
  replace(registry, 'name: "Observation Latency Percentiles"', 'name: (t) => t("Observation Latency Percentiles")');
  replace(registry, 'name: "Model Latencies"', 'name: (t) => t("Model Latencies")');
  replace(registry, 'name: "Score Analytics"', 'name: (t) => t("Score Analytics")');
  replace(registry, 'description: "Total traces with the top trace names"', 'description: (t) => t("Total traces with the top trace names")');
  replace(registry, 'description: "Cost and token usage per model"', 'description: (t) => t("Cost and token usage per model")');
  replace(registry, 'description: "Score counts and averages by name"', 'description: (t) => t("Score counts and averages by name")');
  replace(registry, 'description: "Traffic volume with tabbed trace/observation views"', 'description: (t) => t("Traffic volume with tabbed trace/observation views")');
  replace(registry, 'description: "Cost and usage over time, by model or by type"', 'description: (t) => t("Cost and usage over time, by model or by type")');
  replace(registry, 'description: "Token cost and trace counts per user"', 'description: (t) => t("Token cost and trace counts per user")');
  replace(registry, 'description: "Moving average per score"', 'description: (t) => t("Moving average per score")');
  replace(registry, 'description: "p50–p99 latencies per trace name"', 'description: (t) => t("p50–p99 latencies per trace name")');
  replace(registry, 'description: "p50–p99 root observation latencies per trace name"', 'description: (t) => t("p50–p99 root observation latencies per trace name")');
  replace(registry, 'description: "p50–p99 latencies per generation name"', 'description: (t) => t("p50–p99 latencies per generation name")');
  replace(registry, 'description: "p50–p99 latencies per observation type and name"', 'description: (t) => t("p50–p99 latencies per observation type and name")');
  replace(registry, 'description: "Latency percentiles per LLM, tabbed by percentile"', 'description: (t) => t("Latency percentiles per LLM, tabbed by percentile")');
  replace(registry, 'description: "Per-score charts and distributions for selected scores"', 'description: (t) => t("Per-score charts and distributions for selected scores")');
  replace(registry, 'export function getHomePresetMetadata(\n  presetId: HomeDashboardPresetId,\n  version: ViewVersion,\n): HomePresetMetadata {\n  const { v2, ...metadata } = HOME_PRESET_METADATA[presetId];\n  return version === "v2" && v2 ? { ...metadata, ...v2 } : metadata;\n}', 'export function getHomePresetMetadata(\n  presetId: HomeDashboardPresetId,\n  version: ViewVersion,\n  t: HomePresetTranslator = (message) => message,\n): HomePresetMetadata {\n  const { v2, ...metadata } = HOME_PRESET_METADATA[presetId];\n  const selected = version === "v2" && v2 ? { ...metadata, ...v2 } : metadata;\n  return {\n    name: selected.name(t),\n    description: selected.description(t),\n    illustration: selected.illustration,\n  };\n}');
}
