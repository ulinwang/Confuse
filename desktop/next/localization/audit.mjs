import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { createCoverageManifest } from "./coverage-manifest.mjs";
import { localizationDomains, routeAliases, routeRedirects, routeOwners } from "./manifest.mjs";

const expectedOwnerCounts = {
  home: 1,
  "dashboards-widgets": 6,
  alerts: 4,
  observability: 8,
  topics: 1,
  prompts: 4,
  skills: 3,
  datasets: 9,
  experiments: 2,
  evaluators: 19,
  annotation: 4,
  scores: 2,
  playground: 1,
  gateway: 3,
  "settings-account": 5,
};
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
  const files = localizationDomains.map((entry) => ({
    domain: entry.domain,
    file: path.join(root, "localization/adapters", `${entry.domain}.mjs`),
    scoped: true,
  }));
  for (const name of ["DesktopControls.tsx", "Unavailable.tsx", "local-deployment.ts"]) {
    files.push({ domain: "*", file: path.join(root, "overlay/src/confuse", name), scoped: false });
  }
  for (const { domain, file, scoped } of files) {
    if (!existsSync(file)) continue;
    const source = readFileSync(file, "utf8");
    for (const match of source.matchAll(/\bt\(\s*(["'])((?:\\.|(?!\1).)*)\1/g)) {
      const key = match[2];
      if (!key.includes("${")) literal.push({ domain, key, file, scoped });
    }
    for (const match of source.matchAll(/\bt\(\s*([A-Za-z_$][\w$]*(?:\.[\w$]+)?)/g)) {
      const expression = match[1];
      const call = source.slice(match.index, source.indexOf(")", match.index) + 1);
      const finiteKeys = [...call.matchAll(/\?\s*["']([^"']+)["']\s*:\s*["']([^"']+)["']/g)]
        .flatMap((item) => [item[1], item[2]]);
      if (finiteKeys.length) {
        for (const key of finiteKeys) literal.push({ domain, key, file, scoped });
      } else {
        dynamic.set(`${file}:${expression}`, { domain, expression, file: path.basename(file) });
      }
    }
    for (const match of source.matchAll(/\bt\(\s*(["'])((?:\\.|(?!\1).)*)\1\s*,\s*\{([^}]*)\}/g)) {
      const key = match[2];
      if (key.includes("${")) continue;
      callSitePlaceholders.push({
        domain, key, file,
        values: [...new Set(match[3].split(",").map((part) =>
          part.trim().match(/^([A-Za-z_][A-Za-z0-9_]*)\s*(?::|$)/)?.[1]).filter(Boolean))].sort(),
      });
    }
  }
  return { literal, dynamic: [...dynamic.values()], callSitePlaceholders };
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
  if (routeOwners.length !== 72) errors.push(`Expected 72 owned routes, found ${routeOwners.length}`);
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
  for (const [key, owners] of keyOwners) {
    if (owners.length > 1 && new Set(owners.map((owner) => owner.translation)).size > 1) {
      errors.push(`Conflicting domain translations for ${key}: ${owners.map((owner) => owner.domain).join(", ")}`);
    }
  }

  const source = extractSourceKeys(root);
  const legacyFile = path.join(root, "overlay/src/confuse/messages.zh-CN.json");
  const legacy = existsSync(legacyFile)
    ? parseJsonWithDuplicates(readFileSync(legacyFile, "utf8")).value
    : {};
  for (const [key, translation] of Object.entries(legacy)) {
    const owners = keyOwners.get(key) ?? [];
    if (owners.length !== 1 || owners[0].translation !== translation) {
      errors.push(`Legacy migration mismatch: ${key}`);
    }
  }
  for (const item of source.literal) {
    const chain = item.scoped && item.domain !== "*"
      ? [catalogs[item.domain], catalogs.common].filter(Boolean)
      : Object.values(catalogs);
    if (!chain.some((catalog) => Object.hasOwn(catalog, item.key))) {
      errors.push(`Missing catalog key for ${item.domain}: ${item.key}`);
    }
  }
  for (const call of source.callSitePlaceholders) {
    if (placeholders(call.key).join("\0") !== call.values.join("\0")) {
      errors.push(`Call-site placeholder mismatch for ${call.key} in ${path.basename(call.file)}`);
    }
  }
  for (const [domain, catalog] of Object.entries(catalogs)) {
    for (const key of Object.keys(catalog)) {
      if (!Object.hasOwn(legacy, key) && !source.literal.some((item) => item.key === key)) {
        errors.push(`Stale catalog key: ${domain}/${key}`);
      }
    }
  }
  const dynamicRules = localizationDomains.flatMap((entry) => entry.coverage.dynamicKeys ?? []);
  const resolvedDynamicKeys = [];
  const unresolvedDynamicKeys = [];
  for (const dynamic of source.dynamic) {
    const rule = dynamicRules.find((candidate) =>
      candidate.domain === dynamic.domain && candidate.expression === dynamic.expression);
    if (!rule) {
      unresolvedDynamicKeys.push(dynamic);
      warnings.push(`Unresolved dynamic-key set: ${dynamic.domain}/${dynamic.expression} (${dynamic.file})`);
      continue;
    }
    const keys = rule.catalogs === "all" ? [...keyOwners.keys()] : rule.keys;
    for (const key of keys ?? []) {
      if (!keyOwners.has(key)) errors.push(`Dynamic key is absent from catalogs: ${dynamic.domain}/${key}`);
    }
    resolvedDynamicKeys.push({ ...dynamic, keyCount: keys?.length ?? 0 });
  }

  const stagedCatalog = path.join(root, ".workspace/web/confuse-upstream.json");
  if (existsSync(stagedCatalog)) {
    const staged = JSON.parse(readFileSync(stagedCatalog, "utf8"));
    const stagedRoutes = Object.keys(staged.entries).filter((file) => !file.startsWith("_"));
    for (const route of stagedRoutes) {
      if (!routeOwners.some((owner) => owner.route === route)) errors.push(`Unowned staged route: ${route}`);
    }
    for (const owner of routeOwners) {
      if (!stagedRoutes.includes(owner.route)) errors.push(`Owned route missing from staged source: ${owner.route}`);
    }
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
        }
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
