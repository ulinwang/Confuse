export const coverage = {
  pending: false,
  status: "complete",
  notes: "Home-owned header, filters, dashboard actions, preset metadata and all preset card labels are instrumented. ScoreAnalytics.tsx and its three score chart cards, DataCard widget actions, and VisualizationFrame loading/error/retry states are common-owned composition surfaces covered by the common mission. The managed dashboard definition, custom names, model names, IDs, user values, raw observation levels, query fields and formatter units remain source-identical.",
  dynamicKeys: [],
  reviewedIgnores: [
    {
      file: "packages/shared/src/domain/home-dashboard.ts",
      text: "Overview of traces, costs, scores, usage, and latencies in this project. Shown on the project home page.",
      kind: "property:description",
      reason: "managed-template",
    },
    ...["p50", "p90", "p95", "p99"].map((text) => ({
      file: "features/dashboard/components/LatencyTableCard.tsx",
      text,
      kind: "property:label",
      reason: "technical-value",
    })),
    {
      file: "features/dashboard/components/ModelCostTableCard.tsx",
      text: "USD",
      kind: "property:label",
      reason: "technical-value",
    },
  ],
};
