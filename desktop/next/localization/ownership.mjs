import { matchesTarget } from "./adapt.mjs";
import { localizationDomains, routeOwners } from "./manifest.mjs";

export const requiredSharedTargets = Object.freeze([
  ["features/command-k-menu/CommandMenu.tsx", "shell"],
  ["features/command-k-menu/CommandMenuProvider.tsx", "shell"],
  ["components/CrashModal/CrashModal.tsx", "shell"],
  ["components/ErrorPage.tsx", "shell"],
  ["components/ErrorPageWithSentry.tsx", "shell"],
  ["components/BatchExportTableButton.tsx", "common"],
  ["components/design-system/PaginationBar/PaginationBar.tsx", "common"],
  ["components/date-picker.tsx", "common"],
  ["utils/date-range-utils.ts", "common"],
  ["components/layouts/doc-popup.tsx", "common"],
  ["components/layouts/breadcrumb.tsx", "common"],
  ["components/EntityTitle.tsx", "common"],
  ["components/EntityTitleTabs.tsx", "common"],
  ["components/design-system/DataCard/DataCard.tsx", "common"],
  ["components/table/peek/TablePeekViewTraceDetail.tsx", "common"],
  ["components/table/peek/TablePeekViewObservationDetail.tsx", "common"],
  ["features/navigate-detail-pages/DetailPageNav.tsx", "common"],
  ["features/table/components/TableActionDialog.tsx", "common"],
  ["features/table/components/TableActionMenu.tsx", "common"],
  ["components/ui/SplashScreen.tsx", "common"],
  ["components/ui/breadcrumb.tsx", "common"],
  ["features/filters/config/traces-config.ts", "common"],
  ["features/search-bar/components/QueryInput.tsx", "common"],
  ["features/batch-actions/components/AddObservationsToDatasetDialog/StatusStep.tsx", "datasets"],
  ["packages/shared/src/eventsTable.ts", "observability"],
  ["packages/shared/src/domain/score-configs.ts", "scores"],
  ["packages/shared/src/features/batchAction/types.ts", "settings-account"],
  ["confuse/DesktopControls.tsx", "shell"],
  ["confuse/Unavailable.tsx", "shell"],
  ["confuse/local-deployment.ts", "shell"],
]);

export function ownersForStagedFile(file) {
  let normalized = file.replaceAll("\\", "/");
  if (normalized.startsWith("web/src/")) normalized = normalized.slice(8);
  else if (normalized.startsWith("web/packages/")) normalized = normalized.slice(4);
  else if (normalized.startsWith("src/")) normalized = normalized.slice(4);
  const owners = localizationDomains.filter((entry) => matchesTarget(normalized, entry.targets)).map((entry) => entry.domain);
  if (normalized.startsWith("pages/")) {
    const route = normalized.slice(6);
    owners.push(...routeOwners.filter((owner) => owner.route === route).map((owner) => owner.owner));
    if (route === "_app.tsx" || route === "_error.tsx") owners.push("shell");
  }
  const directOwners = [...new Set(owners)];
  if (directOwners.length) return directOwners;
  return localizationDomains.filter((entry) => matchesTarget(normalized, entry.fallbackTargets ?? [])).map((entry) => entry.domain);
}
