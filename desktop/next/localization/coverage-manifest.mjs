import { localizationDomains, routeAliases, routeOwners, routeRedirects, shellSurfaces } from "./manifest.mjs";

export function createCoverageManifest() {
  return {
    version: 1,
    routeCount: routeOwners.length,
    routes: routeOwners,
    redirects: routeRedirects,
    aliases: routeAliases,
    surfaces: shellSurfaces,
    domains: localizationDomains.map(({ domain, coverage, routes, targets, fallbackTargets }) => ({
      domain,
      pending: coverage.pending,
      status: coverage.status,
      notes: coverage.notes,
      dynamicKeys: coverage.dynamicKeys ?? [],
      reviewedIgnores: coverage.reviewedIgnores ?? [],
      routes,
      targets,
      fallbackTargets: fallbackTargets ?? [],
    })),
  };
}
