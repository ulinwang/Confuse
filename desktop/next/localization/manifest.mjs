import { coverage as annotationCoverage } from "./coverage/annotation.mjs";
import { coverage as alertsCoverage } from "./coverage/alerts.mjs";
import { coverage as commonCoverage } from "./coverage/common.mjs";
import { coverage as dashboardsWidgetsCoverage } from "./coverage/dashboards-widgets.mjs";
import { coverage as datasetsCoverage } from "./coverage/datasets.mjs";
import { coverage as evaluatorsCoverage } from "./coverage/evaluators.mjs";
import { coverage as experimentsCoverage } from "./coverage/experiments.mjs";
import { coverage as gatewayCoverage } from "./coverage/gateway.mjs";
import { coverage as homeCoverage } from "./coverage/home.mjs";
import { coverage as observabilityCoverage } from "./coverage/observability.mjs";
import { coverage as playgroundCoverage } from "./coverage/playground.mjs";
import { coverage as promptsCoverage } from "./coverage/prompts.mjs";
import { coverage as scoresCoverage } from "./coverage/scores.mjs";
import { coverage as settingsAccountCoverage } from "./coverage/settings-account.mjs";
import { coverage as shellCoverage } from "./coverage/shell.mjs";
import { coverage as skillsCoverage } from "./coverage/skills.mjs";
import { coverage as topicsCoverage } from "./coverage/topics.mjs";

const project = "project/[projectId]/";
const organization = "organization/[organizationId]/";
const routes = (...files) => files.map((file) => project + file);

export const shellSurfaces = Object.freeze([
  { route: "_app.tsx", owner: "shell" },
  { route: "_error.tsx", owner: "shell" },
]);

export const localizationDomains = Object.freeze([
  {
    domain: "common", coverage: commonCoverage, routes: [],
    targets: [
      "components/ChatMessages/**", "components/ModelParameters/**",
      "components/PagedSettingsContainer.tsx", "components/design-system/Dialog/Dialog.tsx",
      "components/design-system/charts/internal/VisualizationFrame/VisualizationFrame.tsx",
      "components/design-system/table/**", "components/layouts/MobilePageTitle.tsx",
      "components/layouts/PageTabs.tsx", "components/layouts/page-header.tsx",
      "components/onboarding/**", "components/table/**", "features/filters/**",
      "features/folders/**", "features/search-bar/**",
    ],
  },
  {
    domain: "shell", coverage: shellCoverage, routes: [],
    targets: [
      "components/layouts/app-layout/variants/AuthenticatedLayout.tsx",
      "components/nav/NavMain.tsx", "components/ui/sidebar.tsx",
      "features/app-shell/components/SidebarBorderToggle.tsx",
      "features/app-shell/components/SidebarExpansionToggle.tsx",
      "features/app-shell/components/SidebarNavigation.tsx",
      "features/theming/ThemeToggle.tsx", "pages/_app.tsx", "pages/_error.tsx",
    ],
  },
  {
    domain: "home", coverage: homeCoverage, routes: routes("index.tsx"),
    targets: [
      "features/dashboard/ProjectHomePage.tsx",
      "features/dashboard/components/GenerationLatencyCard.tsx",
      "features/dashboard/components/LatencyTableCard.tsx",
      "features/dashboard/components/ModelCostTableCard.tsx",
      "features/dashboard/components/ModelUsageCard.tsx",
      "features/dashboard/components/ScoresCard.tsx",
      "features/dashboard/components/ScoresTableCard.tsx",
      "features/dashboard/components/TracesAndObservationsTimeSeriesCard.tsx",
      "features/dashboard/components/TracesBarListCard.tsx",
      "features/dashboard/components/UserConsumptionCard.tsx",
      "features/dashboard/components/home-preset-registry.tsx",
    ],
  },
  {
    domain: "dashboards-widgets", coverage: dashboardsWidgetsCoverage,
    routes: routes("dashboards/index.tsx", "dashboards/new.tsx", "dashboards/[dashboardId]/index.tsx", "widgets/index.tsx", "widgets/new.tsx", "widgets/[widgetId]/index.tsx"),
    targets: [
      "features/dashboard/DashboardDetailPage.tsx", "features/dashboard/DashboardsPage.tsx",
      "features/dashboard/NewDashboardPage.tsx", "features/dashboard/components/CloneDashboardDialog.tsx",
      "features/dashboard/components/ConnectedCloneDashboardDialogController.tsx",
      "features/dashboard/components/ConnectedHomeDashboardSelect.tsx",
      "features/dashboard/components/CopyWidgetDialog.tsx", "features/dashboard/components/DashboardTable/**",
      "features/dashboard/components/DashboardWidget.tsx", "features/dashboard/components/EditDialogDashboardContent.tsx",
      "features/dashboard/components/HomeDashboardSelect.tsx", "features/dashboard/components/PresetDashboardWidget.tsx",
      "features/dashboard/components/SelectDashboardDialog.tsx", "features/dashboard/components/SelectWidgetDialog.tsx",
      "features/dashboard/components/WidgetImporter.tsx", "features/navigation/utils/dashboard-tabs.ts",
      "features/widgets/**",
    ],
  },
  {
    domain: "alerts", coverage: alertsCoverage,
    routes: routes("alerts/index.tsx", "alerts/new.tsx", "alerts/[monitorId]/index.tsx", "alerts/[monitorId]/edit.tsx"),
    targets: ["features/monitors/**"],
  },
  {
    domain: "observability", coverage: observabilityCoverage,
    routes: routes("traces/index.tsx", "traces/[traceId].tsx", "observations/index.tsx", "observations/new.tsx", "sessions/index.tsx", "sessions/[sessionId].tsx", "users/index.tsx", "users/[userId].tsx"),
    targets: [
      "features/events/**", "features/navigation/utils/tracing-tabs.ts", "features/sessions/**",
      "features/traces/**", "features/tracing-tables/observations/**", "features/users/**",
    ],
  },
  {
    domain: "topics", coverage: topicsCoverage, routes: routes("topics.tsx"),
    targets: ["features/topics/**"],
  },
  {
    domain: "prompts", coverage: promptsCoverage,
    routes: routes("prompts/[[...folder]].tsx", "prompts/new.tsx", "prompts/prompt-detail.tsx", "prompts/metrics.tsx"),
    targets: ["features/navigation/utils/prompt-tabs.ts", "features/prompts/**"],
  },
  {
    domain: "skills", coverage: skillsCoverage,
    routes: routes("skills/index.tsx", "skills/new.tsx", "skills/[skillName].tsx"),
    targets: ["features/skills/**"],
  },
  {
    domain: "datasets", coverage: datasetsCoverage,
    routes: routes("datasets/index.tsx", "datasets/[datasetId]/index.tsx", "datasets/[datasetId]/items/index.tsx", "datasets/[datasetId]/items/[itemId]/index.tsx", "datasets/[datasetId]/items/[itemId]/runs.tsx", "datasets/[datasetId]/runs/[runId].tsx", "datasets/[datasetId]/experiments/index.tsx", "datasets/[datasetId]/compare/index.tsx", "datasets/[datasetId]/compare/charts.tsx"),
    targets: ["features/datasets/**"],
  },
  {
    domain: "experiments", coverage: experimentsCoverage,
    routes: routes("experiments/index.tsx", "experiments/results.tsx"),
    targets: ["features/batch-actions/components/RunEvaluationDialog/**", "features/experiments/**"],
  },
  {
    domain: "evaluators", coverage: evaluatorsCoverage,
    routes: routes("evals/index.tsx", "evals/new.tsx", "evals/[evaluatorId].tsx", "evals/rules.tsx", "evals/remap.tsx", "evals/default-model.tsx", "evals/v2/index.tsx", "evals/v2/new.tsx", "evals/v2/[evaluatorId].tsx", "evals/v2/rules.tsx", "evals/legacy/index.tsx", "evals/legacy/new.tsx", "evals/legacy/[evaluatorId].tsx", "evals/templates/index.tsx", "evals/templates/new.tsx", "evals/templates/[id].tsx", "evals/configs/index.tsx", "evals/configs/new.tsx", "evals/configs/[configId].tsx"),
    targets: ["features/evals/**"],
  },
  {
    domain: "annotation", coverage: annotationCoverage,
    routes: routes("annotation-queues/index.tsx", "annotation-queues/[queueId]/index.tsx", "annotation-queues/[queueId]/items/index.tsx", "annotation-queues/[queueId]/items/[itemId].tsx"),
    targets: ["features/annotation-queues/**"],
  },
  {
    domain: "scores", coverage: scoresCoverage, routes: routes("scores/index.tsx", "scores/analytics.tsx"),
    targets: ["features/score-analytics/**", "features/score-configs/**", "features/scores/**"],
  },
  {
    domain: "playground", coverage: playgroundCoverage, routes: routes("playground.tsx"),
    targets: ["features/playground/**"],
  },
  {
    domain: "gateway", coverage: gatewayCoverage,
    routes: [organization + "index.tsx", organization + "ai-gateway/index.tsx", organization + "ai-gateway/[page].tsx"],
    targets: ["features/ai-gateway/**", "features/organizations/components/OrganizationProjectOverview.tsx"],
  },
  {
    domain: "settings-account", coverage: settingsAccountCoverage,
    routes: ["account/settings/index.tsx", ...routes("settings/index.tsx", "settings/[page].tsx", "settings/models/[modelId].tsx", "models.tsx")],
    targets: [
      "features/account/**", "features/batch-actions/components/BatchActionsSettingsPage.tsx",
      "features/batch-actions/components/BatchActionsTable/**", "features/batch-exports/**",
      "features/developer-tools/**", "features/models/**", "features/projects/**",
      "features/public-api/**", "features/settings/SettingsPage.tsx",
    ],
  },
]);

export const routeRedirects = Object.freeze([
  { route: project + "models.tsx", destination: "/project/{projectId}/settings/models" },
  { route: project + "datasets/[datasetId]/index.tsx", destination: "/project/{projectId}/datasets/{datasetId}/items" },
  { route: project + "datasets/[datasetId]/items/[itemId]/runs.tsx", destination: "v4: /project/{projectId}/datasets/{datasetId}/items/{itemId}; v3: legacy dataset-item runs table" },
  { route: project + "datasets/[datasetId]/runs/[runId].tsx", destination: "v4: /project/{projectId}/experiments/results; v3: legacy dataset-run detail" },
  { route: project + "evals/configs/index.tsx", destination: "/project/{projectId}/evals/legacy" },
  { route: project + "evals/configs/new.tsx", destination: "/project/{projectId}/evals/legacy/new" },
  { route: project + "evals/configs/[configId].tsx", destination: "/project/{projectId}/evals/legacy/{configId}" },
  { route: organization + "ai-gateway/[page].tsx", destination: "legacy providers slug: /organization/{organizationId}/ai-gateway/models" },
]);

export const routeAliases = Object.freeze([
  { route: project + "observations/new.tsx", destination: "features/events/EventsPage.tsx (new Events table)" },
  { route: project + "alerts/[monitorId]/index.tsx", destination: "features/monitors/pages/EditMonitorPage.tsx (shared with alert edit)" },
  { route: project + "alerts/[monitorId]/edit.tsx", destination: "features/monitors/pages/EditMonitorPage.tsx (shared with alert view)" },
  { route: project + "evals/index.tsx", destination: "features/evals/v2/pages/EvaluatorsPage.tsx" },
  { route: project + "evals/v2/index.tsx", destination: "features/evals/v2/pages/EvaluatorsPage.tsx" },
]);

export const routeOwners = Object.freeze(localizationDomains.flatMap((entry) =>
  entry.routes.map((route) => ({ route, owner: entry.domain }))));
