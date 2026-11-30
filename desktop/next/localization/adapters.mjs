import { createAdapterContext } from "./adapt.mjs";
import { localizationDomains } from "./manifest.mjs";

export async function runLocalizationAdapters(src) {
  const reports = [];
  for (const entry of localizationDomains) {
    const { adapt } = await import(new URL(`adapters/${entry.domain}.mjs`, import.meta.url));
    const context = createAdapterContext({ src, domain: entry.domain, targets: entry.targets });
    await adapt(context);
    reports.push(context.report());
  }
  return { version: 1, domains: reports };
}
