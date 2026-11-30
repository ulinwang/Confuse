const assert = require("node:assert/strict");
const test = require("node:test");
const domain = "dashboards-widgets";
test(`${domain} adapter, catalog and coverage contract`, async () => {
  const { localizationDomains } = await import("../next/localization/manifest.mjs");
  const entry = localizationDomains.find((candidate) => candidate.domain === domain);
  assert(entry);
  assert.equal(typeof entry.coverage.pending, "boolean");
  assert.equal(typeof (await import(`../next/localization/adapters/${domain}.mjs`)).adapt, "function");
  const report = (await import("../next/localization/audit.mjs")).auditLocalization();
  assert.deepEqual(report.errors.filter((error) => error.includes(domain)), []);
});
