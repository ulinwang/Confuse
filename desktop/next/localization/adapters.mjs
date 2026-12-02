import { createAdapterContext } from "./adapt.mjs";
import { localizationDomains } from "./manifest.mjs";

export async function runLocalizationAdapters(src) {
  const reports = [];
  for (const entry of localizationDomains) {
    if (entry.overlaySources) continue;
    const { adapt } = await import(new URL(`adapters/${entry.domain}.mjs`, import.meta.url));
    const context = createAdapterContext({
      src,
      domain: entry.domain,
      targets: entry.targets,
      fallbackTargets: entry.fallbackTargets,
      exclusiveTargets: localizationDomains.filter((candidate) => candidate.domain !== entry.domain).flatMap((candidate) => candidate.targets),
    });
    await adapt(context);
    reports.push(context.report());
  }
  return { version: 1, domains: reports };
}
