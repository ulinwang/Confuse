import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createCoverageManifest } from "./coverage-manifest.mjs";
import { localizationDomains, routeAliases, routeRedirects, routeOwners } from "./manifest.mjs";
import { ownersForStagedFile, requiredSharedTargets } from "./ownership.mjs";
import { collectRouteCoverage, dynamicDeclarationKeys, evaluateRouteCoverage, parseLocalizationSource } from "./route-coverage.mjs";
import pathHelpers from "../paths.cjs";

const expectedOwnerCounts = {
  home: 1,
  "dashboards-widgets": 6,
  alerts: 4,
  observability: 8,
  topics: 1,
  prompts: 4,
  skills: 3,
  datasets: 9,
  benchmarks: 2,
  experiments: 2,
  evaluators: 19,
  annotation: 4,
  scores: 2,
  playground: 1,
  gateway: 3,
  "settings-account": 5,
};
const expectedRouteCount = Object.values(expectedOwnerCounts).reduce((total, count) => total + count, 0);
const placeholderPattern = /\{([A-Za-z_][A-Za-z0-9_]*)\}/g;

export function placeholders(text) {
  return [...new Set([...text.matchAll(placeholderPattern)].map((match) => match[1]))].sort();
}

export function parseJsonWithDuplicates(text) {
  let offset = 0;
  const duplicates = [];
  const whitespace = () => { while (/\s/.test(text[offset] ?? "")) offset += 1; };
  function string() {
    const start = offset;
    if (text[offset++] !== '"') throw new Error("Expected JSON string");
    while (offset < text.length) {
      if (text[offset] === '"') return JSON.parse(text.slice(start, ++offset));
      if (text[offset] === "\\") offset += 1;
      offset += 1;
    }
    throw new Error("Unterminated JSON string");
  }
  function value() {
    whitespace();
    if (text[offset] === '"') return string();
    if (text[offset] === "{") {
      offset += 1;
      const result = {};
      const keys = new Set();
      whitespace();
      if (text[offset] === "}") { offset += 1; return result; }
      while (offset < text.length) {
        whitespace();
        const key = string();
        if (keys.has(key)) duplicates.push(key);
        keys.add(key);
        whitespace();
        if (text[offset++] !== ":") throw new Error("Expected colon after JSON key");
        result[key] = value();
        whitespace();
        if (text[offset] === "}") { offset += 1; return result; }
        if (text[offset++] !== ",") throw new Error("Expected comma in JSON object");
      }
      throw new Error("Unterminated JSON object");
    }
    if (text[offset] === "[") {
      offset += 1;
      const result = [];
      whitespace();
      if (text[offset] === "]") { offset += 1; return result; }
      while (offset < text.length) {
        result.push(value());
        whitespace();
        if (text[offset] === "]") { offset += 1; return result; }
        if (text[offset++] !== ",") throw new Error("Expected comma in JSON array");
      }
      throw new Error("Unterminated JSON array");
    }
    for (const literal of ["true", "false", "null"]) {
      if (text.startsWith(literal, offset)) { offset += literal.length; return JSON.parse(literal); }
    }
    const match = text.slice(offset).match(/^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/);
    if (!match) throw new Error(`Unexpected JSON token at offset ${offset}`);
    offset += match[0].length;
    return Number(match[0]);
  }
  const result = value();
  whitespace();
  if (offset !== text.length) throw new Error(`Unexpected JSON content at offset ${offset}`);
  return { value: result, duplicates };
}

function recursiveOverlap(left, right) {
  const leftBase = left.endsWith("/**") ? left.slice(0, -2) : null;
  const rightBase = right.endsWith("/**") ? right.slice(0, -2) : null;
  if (left === right) return true;
  if (leftBase && right.startsWith(leftBase)) return true;
  if (rightBase && left.startsWith(rightBase)) return true;
  return false;
}

function catalogPath(root, domain) {
  return path.join(root, "overlay/src/confuse/i18n/catalogs/zh-CN", `${domain}.json`);
}

function extractSourceKeys(root) {
  const literal = [];
  const dynamic = new Map();
  const callSitePlaceholders = [];
  const invalid = [];
  const files = localizationDomains.flatMap((entry) => {
    const paths = entry.overlaySources?.map((file) => ["overlay/src", file]) ??
      [["localization/adapters", `${entry.domain}.mjs`]];
    return paths.map(([directory, file]) => ({ domain: entry.domain, file: path.join(root, directory, file), scoped: true }));
  });
  for (const name of ["DesktopControls.tsx", "Unavailable.tsx", "local-deployment.ts"]) {
    files.push({ domain: "*", file: path.join(root, "overlay/src/confuse", name), scoped: false });
  }
  for (const { domain, file, scoped } of files) {
    if (!existsSync(file)) continue;
    const pending = [readFileSync(file, "utf8")];
    const parsed = new Set();
    while (pending.length) {
      const text = pending.pop();
      if (parsed.has(text)) continue;
      parsed.add(text);
      const analysis = parseLocalizationSource(file, text);
      pending.push(...analysis.literals);
      for (const call of analysis.calls) {
        if (call.invalid) invalid.push({ domain, file, message: call.invalid });
        if (call.dynamic) {
          dynamic.set(`${file}:${call.dynamic}`, { domain, expression: call.dynamic, file: path.basename(file) });
          continue;
        }
        if (typeof call.key !== "string") continue;
        literal.push({ domain, key: call.key, file, scoped });
        if (call.substitutions) {
          callSitePlaceholders.push({
            domain, key: call.key, forms: call.forms ?? [call.key], values: call.substitutions, file,
          });
        }
      }
    }
  }
  return { literal, dynamic: [...dynamic.values()], callSitePlaceholders, invalid };
}

export function auditLocalization(options = {}) {
  const root = options.root ?? path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
  const requireComplete = options.requireComplete ?? false;
  const errors = [];
  const warnings = [];
  const catalogs = {};
  const keyOwners = new Map();
  const glossary = parseJsonWithDuplicates(readFileSync(path.join(root, "localization/glossary.json"), "utf8")).value;
  const coverage = createCoverageManifest();

  for (const [index, owner] of routeOwners.entries()) {
    if (routeOwners.findIndex((candidate) => candidate.route === owner.route) !== index) {
      errors.push(`Duplicate route owner: ${owner.route}`);
    }
  }
  if (routeOwners.length !== expectedRouteCount) {
    errors.push(`Expected ${expectedRouteCount} owned routes, found ${routeOwners.length}`);
  }
  for (const [domain, expected] of Object.entries(expectedOwnerCounts)) {
    const actual = routeOwners.filter((owner) => owner.owner === domain).length;
    if (actual !== expected) errors.push(`${domain} owns ${actual} routes; expected ${expected}`);
  }
  const knownDomains = new Set(localizationDomains.map((entry) => entry.domain));
  for (const owner of routeOwners) {
    if (!knownDomains.has(owner.owner)) errors.push(`Unknown route owner ${owner.owner}: ${owner.route}`);
  }
  for (const redirect of [...routeRedirects, ...routeAliases]) {
    if (!routeOwners.some((owner) => owner.route === redirect.route)) {
      errors.push(`Redirect/alias has no owned source route: ${redirect.route}`);
    }
    if (!redirect.destination) errors.push(`Redirect/alias destination is not explicit: ${redirect.route}`);
  }
  for (const [file, expectedOwner] of requiredSharedTargets) {
    const owners = ownersForStagedFile(file);
    if (owners.length !== 1 || owners[0] !== expectedOwner) {
      errors.push(`Required shared target must have only ${expectedOwner} ownership: ${file} (${owners.join(", ") || "unowned"})`);
    }
  }
  for (const [index, entry] of localizationDomains.entries()) {
    const seen = new Set();
    for (const target of entry.targets) {
      if (seen.has(target)) errors.push(`Duplicate target in ${entry.domain}: ${target}`);
      seen.add(target);
      for (const other of localizationDomains.slice(index + 1)) {
        for (const candidate of other.targets) {
          if (recursiveOverlap(target, candidate)) {
            errors.push(`Duplicate adapter targets: ${entry.domain} (${target}) and ${other.domain} (${candidate})`);
          }
        }
      }
    }
  }

  for (const entry of localizationDomains) {
    const file = catalogPath(root, entry.domain);
    if (!existsSync(file)) {
      errors.push(`Missing catalog: ${entry.domain}`);
      continue;
    }
    let parsed;
    try {
      parsed = parseJsonWithDuplicates(readFileSync(file, "utf8"));
    } catch (error) {
      errors.push(`Invalid catalog ${entry.domain}: ${error.message}`);
      continue;
    }
    for (const key of parsed.duplicates) errors.push(`Duplicate JSON key ${entry.domain}: ${key}`);
    catalogs[entry.domain] = parsed.value;
    for (const [key, translation] of Object.entries(parsed.value)) {
      if (typeof translation !== "string" || !translation) {
        errors.push(`Catalog value must be a non-empty string: ${entry.domain}/${key}`);
        continue;
      }
      const sourcePlaceholders = placeholders(key);
      if (sourcePlaceholders.join("\0") !== placeholders(translation).join("\0")) {
        errors.push(`Placeholder mismatch: ${entry.domain}/${key}`);
      }
      if (!keyOwners.has(key)) keyOwners.set(key, []);
      keyOwners.get(key).push({ domain: entry.domain, translation });
      for (const rule of glossary.rejectedVariants) {
        for (const rejected of rule.rejected) {
          if (translation.includes(rejected) && !glossary.contextualExceptions.some((exception) =>
            exception.domain === entry.domain && exception.key === key && exception.rejected === rejected)) {
            errors.push(`Rejected ${rule.english} variant “${rejected}”: ${entry.domain}/${key}`);
          }
        }
      }
      const term = glossary.terms.find((candidate) => candidate.english === key);
      if (term && translation !== term.chinese) {
        errors.push(`Glossary mismatch for ${key}: expected ${term.chinese}, found ${translation}`);
      }
    }
  }
  const source = extractSourceKeys(root);
  const legacyFile = path.join(root, "overlay/src/confuse/messages.zh-CN.json");
  const legacy = existsSync(legacyFile)
    ? parseJsonWithDuplicates(readFileSync(legacyFile, "utf8")).value
    : {};
  const legacyOwners = parseJsonWithDuplicates(readFileSync(path.join(root, "localization/legacy-owners.json"), "utf8")).value;
  const legacyOwnerEntries = Object.entries(legacyOwners).flatMap(([domain, keys]) => keys.map((key) => ({ domain, key })));
  if (legacyOwnerEntries.length !== Object.keys(legacy).length ||
      new Set(legacyOwnerEntries.map((entry) => entry.key)).size !== legacyOwnerEntries.length) {
    errors.push("Legacy owner manifest must assign every legacy key exactly once");
  }
  for (const { domain, key } of legacyOwnerEntries) {
    if (!Object.hasOwn(legacy, key) || catalogs[domain]?.[key] !== legacy[key]) {
      errors.push(`Legacy owner migration mismatch: ${domain}/${key}`);
    }
  }
  for (const key of Object.keys(legacy)) {
    if (!legacyOwnerEntries.some((entry) => entry.key === key)) errors.push(`Legacy key has no declared owner: ${key}`);
  }
  for (const item of source.literal) {
    const chain = item.scoped && item.domain !== "*"
      ? [catalogs[item.domain], catalogs.common].filter(Boolean)
      : [legacy];
    if (!chain.some((catalog) => Object.hasOwn(catalog, item.key))) {
      errors.push(`Missing catalog key for ${item.domain}: ${item.key}`);
    }
  }
  for (const call of source.invalid) {
    errors.push(`${call.message} for ${call.domain} in ${path.basename(call.file)}`);
  }
  for (const call of source.callSitePlaceholders) {
    const expected = [...new Set(call.forms.flatMap((form) => placeholders(form)))].sort();
    if (expected.join("\0") !== call.values.join("\0")) {
      errors.push(`Call-site placeholder mismatch for ${call.key} in ${path.basename(call.file)}`);
    }
    for (const form of call.forms) {
      if (placeholders(form).join("\0") !== expected.join("\0")) {
        errors.push(`Descriptor placeholder mismatch for ${call.key} in ${path.basename(call.file)}`);
      }
    }
  }
  const sourceKeys = new Set(source.literal.map((item) => item.key));
  const dynamicRules = localizationDomains.flatMap((entry) => entry.coverage.dynamicKeys ?? []);
  const resolvedDynamicKeys = [];
  const unresolvedDynamicKeys = [];
  for (const dynamic of source.dynamic) {
    const rule = dynamicRules.find((candidate) =>
      (candidate.domain === dynamic.domain || candidate.domain === "*") && candidate.expression === dynamic.expression);
    if (!rule) {
      unresolvedDynamicKeys.push(dynamic);
      warnings.push(`Unresolved dynamic-key set: ${dynamic.domain}/${dynamic.expression} (${dynamic.file})`);
      continue;
    }
    const declaration = dynamicDeclarationKeys(rule, legacy);
    if (declaration.error) {
      errors.push(declaration.error);
      unresolvedDynamicKeys.push(dynamic);
      warnings.push(`Invalid dynamic-key declaration: ${dynamic.domain}/${dynamic.expression}`);
      continue;
    }
    for (const key of declaration.keys) {
      sourceKeys.add(key);
      if (!keyOwners.has(key)) errors.push(`Dynamic key is absent from catalogs: ${dynamic.domain}/${key}`);
    }
    resolvedDynamicKeys.push({ ...dynamic, keyCount: declaration.keys.length });
  }

  const adaptationReport = path.join(root, ".workspace/web/confuse-localization.json");
  if (existsSync(adaptationReport)) {
    const report = JSON.parse(readFileSync(adaptationReport, "utf8"));
    for (const domain of report.domains) {
      const entry = localizationDomains.find((candidate) => candidate.domain === domain.domain);
      if (!entry) {
        errors.push(`Adaptation report has unknown domain: ${domain.domain}`);
        continue;
      }
      for (const key of domain.sourceKeys) {
        if (![catalogs[domain.domain], catalogs.common].filter(Boolean).some((catalog) => Object.hasOwn(catalog, key))) {
          errors.push(`Adapted source key is absent from domain/common catalogs: ${domain.domain}/${key}`);
        } else {
          sourceKeys.add(key);
        }
      }
    }
  }

  for (const [domain, catalog] of Object.entries(catalogs)) {
    for (const key of Object.keys(catalog)) {
      if (!Object.hasOwn(legacy, key) && !sourceKeys.has(key)) {
        errors.push(`Stale catalog key: ${domain}/${key}`);
      }
    }
  }

  const stagedCatalog = path.join(root, ".workspace/web/confuse-upstream.json");
  if (existsSync(stagedCatalog)) {
    const staged = JSON.parse(readFileSync(stagedCatalog, "utf8"));
    const stagedRoutes = pathHelpers.workspacePages(staged);
    for (const route of stagedRoutes) {
      if (!routeOwners.some((owner) => owner.route === route)) errors.push(`Unowned staged route: ${route}`);
    }
    for (const owner of routeOwners) {
      if (!stagedRoutes.includes(owner.route)) errors.push(`Owned route missing from staged source: ${owner.route}`);
    }
  }

  let routeCoverage = null;
  if (requireComplete) {
    const web = options.web ?? path.join(root, ".workspace/web");
    if (!existsSync(path.join(web, "confuse-upstream.json")) || !existsSync(path.join(web, "confuse-aliases.json"))) {
      errors.push("Require-complete needs a staged build with route and alias manifests");
    } else {
      const closures = collectRouteCoverage(web);
      const evaluated = evaluateRouteCoverage(closures, { catalogs, legacy });
      errors.push(...evaluated.errors);
      for (const dynamic of evaluated.dynamicCalls) {
        errors.push(`Unresolved route dynamic-key set: ${dynamic.owner ?? "unowned"}/${dynamic.expression} (${dynamic.file}:${dynamic.line})`);
      }
      const byFile = new Map();
      for (const candidate of evaluated.unreviewed) {
        if (!byFile.has(candidate.file)) byFile.set(candidate.file, []);
        byFile.get(candidate.file).push(candidate);
      }
      const groups = [...byFile.entries()];
      for (const [file, candidates] of groups.slice(0, 250)) {
        const owner = candidates[0].owner ?? "unowned";
        const examples = candidates.slice(0, 3).map((candidate) => candidate.text).join(" | ");
        errors.push(`Unreviewed UI candidates in ${file} (${owner}, ${candidates.length}): ${examples}`);
      }
      if (groups.length > 250) errors.push(`Additional files with unreviewed UI candidates: ${groups.length - 250}`);
      routeCoverage = {
        revision: closures.revision,
        routeCount: Object.keys(closures.routes).length,
        surfaceCount: Object.keys(closures.surfaces).length,
        fileCount: closures.files.length,
        candidateCount: closures.files.reduce((sum, file) => sum + file.candidates.length, 0),
        translationCallCount: closures.files.reduce((sum, file) => sum + file.calls.length, 0),
        unreviewedCount: evaluated.unreviewed.length,
        unownedCount: evaluated.unowned.length,
        unresolvedDynamicCount: evaluated.dynamicCalls.length,
        routes: Object.fromEntries(Object.entries(closures.routes).map(([route, files]) => [route, files.length])),
        surfaces: Object.fromEntries(Object.entries(closures.surfaces).map(([surface, files]) => [surface, files.length])),
        unreviewed: evaluated.unreviewed,
      };
      if (routeCoverage.routeCount !== expectedRouteCount || routeCoverage.surfaceCount !== 2) {
        errors.push(`Route closure coverage mismatch: ${routeCoverage.routeCount} routes and ${routeCoverage.surfaceCount} surfaces`);
      }
      for (const [route, files] of Object.entries(closures.routes)) {
        if (files.length === 0) errors.push(`Route import closure is empty: ${route}`);
      }
      for (const [surface, files] of Object.entries(closures.surfaces)) {
        if (files.length === 0) errors.push(`Shared surface import closure is empty: ${surface}`);
      }
    }
  }

  const pendingDomains = coverage.domains.filter((domain) => domain.pending).map((domain) => domain.domain);
  if (requireComplete) {
    if (pendingDomains.length) errors.push(`Pending localization coverage: ${pendingDomains.join(", ")}`);
    for (const dynamic of unresolvedDynamicKeys) errors.push(`Unresolved dynamic-key set: ${dynamic.domain}/${dynamic.expression}`);
  }
  return {
    ok: errors.length === 0,
    requireComplete,
    routeCount: routeOwners.length,
    surfaceCount: coverage.surfaces.length,
    domainCount: localizationDomains.length,
    catalogKeyCount: Object.values(catalogs).reduce((sum, catalog) => sum + Object.keys(catalog).length, 0),
    legacyKeyCount: Object.keys(legacy).length,
    pendingDomains,
    redirects: routeRedirects,
    aliases: routeAliases,
    dynamicKeys: unresolvedDynamicKeys,
    resolvedDynamicKeys,
    routeCoverage,
    warnings,
    errors,
  };
}

export function formatLocalizationReport(report) {
  const lines = [
    `Localization audit: ${report.routeCount} routes, ${report.surfaceCount} shared surfaces, ${report.domainCount} domains, ${report.catalogKeyCount} zh-CN keys.`,
    `Legacy migration: ${report.legacyKeyCount} entries checked.`,
    `Pending coverage (${report.pendingDomains.length}): ${report.pendingDomains.join(", ") || "none"}.`,
    `Unresolved dynamic-key sets: ${report.dynamicKeys.length}.`,
  ];
  if (report.routeCoverage) {
    lines.push(`Route closures: ${report.routeCoverage.routeCount} routes, ${report.routeCoverage.surfaceCount} surfaces, ${report.routeCoverage.fileCount} files, ${report.routeCoverage.candidateCount} candidates, ${report.routeCoverage.unreviewedCount} unreviewed.`);
  }
  for (const warning of report.warnings) lines.push(`WARN ${warning}`);
  for (const error of report.errors) lines.push(`ERROR ${error}`);
  lines.push(report.ok
    ? report.requireComplete ? "Localization audit passed in require-complete mode." : "Localization baseline audit passed; pending coverage is not claimed complete."
    : "Localization audit failed.");
  return lines.join("\n");
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const report = auditLocalization({
    requireComplete: process.argv.includes("--require-complete"),
  });
  if (process.argv.includes("--json")) console.log(JSON.stringify(report, null, 2));
  else console.log(formatLocalizationReport(report));
  if (!report.ok) process.exitCode = 1;
}
