import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import ts from "typescript";
import { localizationDomains, routeOwners, shellSurfaces } from "./manifest.mjs";
import { ownersForStagedFile } from "./ownership.mjs";

const visibleAttributes = new Set([
  "title", "label", "description", "header", "placeholder", "aria-label", "help",
  "text", "tooltip", "emptyMessage", "noResultsMessage", "disabledReason", "closeLabel",
]);
const visibleProperties = new Set([
  "title", "label", "description", "header", "placeholder", "help", "text", "message",
  "tooltip", "emptyMessage", "noResultsMessage", "disabledReason", "closeLabel",
  "confirmLabel", "cancelLabel", "submitLabel", "saveLabel", "deleteLabel", "actionLabel",
]);
const ignoreReasons = new Set([
  "technical-value", "saved-name", "user-content", "raw-enum", "code", "server-value",
  "managed-template", "infrastructure",
]);
const technicalValues = new Set([
  "Langfuse", "Confuse", "Kimi Code", "Codex", "Claude Code", "DeepSeek Harness", "Pi", "Halo",
  "OpenAI", "Anthropic", "Azure", "Slack", "GitHub", "PostHog", "Mixpanel", "PagerDuty",
  "API", "SDK", "LLM", "MCP", "CLI", "OTLP", "OpenTelemetry", "ID", "Token", "JSON",
  "JSONL", "CSV", "YAML", "Markdown", "SSE", "HTTP", "Webhook", "SKILL.md", "production", "latest",
]);

function propertyName(node, source) {
  if (!node) return null;
  if (ts.isIdentifier(node) || ts.isStringLiteralLike(node) || ts.isNumericLiteral(node)) return node.text;
  return node.getText(source);
}

function messageText(node) {
  if (ts.isStringLiteralLike(node)) return node.text;
  if (ts.isTemplateExpression(node)) return node.getText();
  return null;
}

function substitutionNames(node) {
  if (!node || !ts.isObjectLiteralExpression(node)) return null;
  return [...new Set(node.properties.map((property) => {
    if (ts.isPropertyAssignment(property) || ts.isShorthandPropertyAssignment(property) || ts.isMethodDeclaration(property)) {
      return propertyName(property.name);
    }
    return null;
  }).filter(Boolean))].sort();
}

function descriptor(node) {
  if (!node || !ts.isObjectLiteralExpression(node)) return null;
  const values = {};
  for (const property of node.properties) {
    if (!ts.isPropertyAssignment(property)) continue;
    const name = propertyName(property.name);
    if (["key", "one", "other"].includes(name)) {
      const text = messageText(property.initializer);
      if (text !== null) values[name] = text;
    }
  }
  if (!values.one || !values.other) return { invalid: true };
  return { key: values.key ?? values.other, forms: [values.one, values.other] };
}

function translationName(expression, source) {
  if (ts.isIdentifier(expression)) return expression.text;
  if (ts.isPropertyAccessExpression(expression) && ["t", "rich", "enumLabel"].includes(expression.name.text)) return expression.name.text;
  if (ts.isPropertyAccessExpression(expression)) return expression.getText(source);
  return expression.getText(source);
}

function technicalIgnore(text) {
  const normalized = text.trim();
  if (!normalized) return "infrastructure";
  if (!/[A-Za-z\u3400-\u9fff]/.test(normalized)) return "technical-value";
  if (technicalValues.has(normalized)) return "technical-value";
  if (/^(?:https?:|confuse-ui:|\/|~\/|\.{1,2}\/|[A-Za-z]:\\)/.test(normalized)) return "technical-value";
  if (/^(?:[a-z0-9_-]+\.)+(?:json|jsonl|csv|yaml|yml|md|toml|ts|tsx|js|mjs|cjs|py|sh|txt|xml|html|css|png|jpe?g|svg|webp|zip|gz|lock)$/i.test(normalized)) return "technical-value";
  return null;
}

export function dynamicDeclarationKeys(rule, legacy) {
  if (!rule || typeof rule.domain !== "string" || !rule.domain) return { error: "Dynamic declaration requires a domain" };
  if (typeof rule.expression !== "string" || !rule.expression) return { error: "Dynamic declaration requires an expression" };
  if (rule.catalogs === "all") return { error: `Unbounded dynamic declaration: ${rule.domain}/${rule.expression}` };
  if (rule.catalogs !== undefined && rule.catalogs !== "legacy") return { error: `Unknown dynamic catalog declaration: ${rule.domain}/${rule.expression}` };
  if (rule.catalogs === "legacy" && rule.keys !== undefined) return { error: `Dynamic declaration cannot combine catalogs and keys: ${rule.domain}/${rule.expression}` };
  const keys = rule.catalogs === "legacy" ? Object.keys(legacy) : rule.keys;
  if (!Array.isArray(keys) || keys.length === 0) return { error: `Dynamic declaration requires a non-empty finite keys set: ${rule.domain}/${rule.expression}` };
  if (keys.some((key) => typeof key !== "string" || !key)) return { error: `Dynamic declaration contains an empty key: ${rule.domain}/${rule.expression}` };
  if (new Set(keys).size !== keys.length) return { error: `Dynamic declaration contains duplicate keys: ${rule.domain}/${rule.expression}` };
  return { keys };
}

export function parseLocalizationSource(file, text) {
  const source = ts.createSourceFile(file, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
  const analysis = analyzeLocalizationFile(file, source);
  if (analysis.calls.length > 0 || !/\b(?:t|rich|enumLabel)\s*\(/.test(text)) return analysis;
  for (const wrappedText of [
    `const __localization = (${text});`,
    `const __localization = <div ${text} />;`,
    `const __localization = (true ${text});`,
  ]) {
    const wrappedSource = ts.createSourceFile(file, wrappedText, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
    const wrapped = analyzeLocalizationFile(file, wrappedSource);
    if (wrapped.calls.length > 0) return { ...analysis, calls: wrapped.calls, literals: [...analysis.literals, ...wrapped.literals] };
  }
  return analysis;
}

export function analyzeLocalizationFile(file, source) {
  const candidates = [];
  const calls = [];
  const literals = [];
  const dependencies = new Set();
  const hookDomains = [...source.text.matchAll(/useDesktopLocale\(\s*["']([^"']+)["']/g)].map((match) => match[1]);
  const scopeDomain = hookDomains.length === 1 ? hookDomains[0] : null;
  const unscopedHook = /useDesktopLocale\(\s*\)/.test(source.text);

  function addCandidate(node, text, kind) {
    const normalized = text.replace(/\s+/g, " ").trim();
    if (!normalized) return;
    const position = source.getLineAndCharacterOfPosition(node.getStart());
    candidates.push({ text: normalized, kind, line: position.line + 1 });
  }

  function addTranslation(node, api) {
    const args = node.arguments;
    if (api === "enumLabel") {
      const labels = args[1];
      if (!labels || !ts.isObjectLiteralExpression(labels)) {
        calls.push({ api, invalid: "enumLabel requires a finite object label map", line: source.getLineAndCharacterOfPosition(node.getStart()).line + 1 });
        return;
      }
      for (const property of labels.properties) {
        if (!ts.isPropertyAssignment(property)) {
          calls.push({ api, invalid: "enumLabel entries must be static properties", line: source.getLineAndCharacterOfPosition(property.getStart()).line + 1 });
          continue;
        }
        const raw = propertyName(property.name);
        const text = messageText(property.initializer);
        const message = text === null ? descriptor(property.initializer) : { key: text, forms: [text] };
        calls.push({
          api, raw, key: message?.key, forms: message?.forms, invalid: message?.invalid ? "Invalid enum message descriptor" : null,
          substitutions: substitutionNames(args[2]), scopeDomain, unscopedHook,
          line: source.getLineAndCharacterOfPosition(property.getStart()).line + 1,
        });
      }
      return;
    }

    const first = args[0];
    if (!first) return;
    const text = messageText(first);
    const message = text === null ? descriptor(first) : { key: text, forms: [text] };
    if (message) {
      calls.push({
        api, key: message.key, forms: message.forms,
        invalid: message.invalid ? `${api} requires valid English one/other strings` : null,
        substitutions: substitutionNames(args[1]), scopeDomain, unscopedHook,
        line: source.getLineAndCharacterOfPosition(node.getStart()).line + 1,
      });
      return;
    }
    if (ts.isConditionalExpression(first)) {
      const whenTrue = messageText(first.whenTrue);
      const whenFalse = messageText(first.whenFalse);
      if (whenTrue !== null && whenFalse !== null) {
        for (const key of [whenTrue, whenFalse]) calls.push({
          api, key, forms: [key], substitutions: substitutionNames(args[1]), scopeDomain, unscopedHook,
          line: source.getLineAndCharacterOfPosition(node.getStart()).line + 1,
        });
        return;
      }
    }
    calls.push({
      api, dynamic: first.getText(source), substitutions: substitutionNames(args[1]), scopeDomain, unscopedHook,
      line: source.getLineAndCharacterOfPosition(node.getStart()).line + 1,
    });
  }

  function addDependency(node) {
    if (node && ts.isStringLiteralLike(node)) dependencies.add(node.text);
  }

  function visit(node) {
    if (ts.isStringLiteralLike(node)) literals.push(node.text);
    if (ts.isJsxText(node)) {
      literals.push(node.text.replaceAll("&quot;", '"').replaceAll("&apos;", "'")
        .replaceAll("&#39;", "'").replaceAll("&#x27;", "'").replaceAll("&amp;", "&"));
    }
    if (ts.isImportDeclaration(node) && !node.importClause?.isTypeOnly) {
      addDependency(node.moduleSpecifier);
    } else if (ts.isExportDeclaration(node) && !node.isTypeOnly) {
      addDependency(node.moduleSpecifier);
    } else if (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword) {
      addDependency(node.arguments[0]);
    }

    if (ts.isJsxText(node)) {
      addCandidate(node, node.getText(source), "jsx");
    } else if (ts.isJsxAttribute(node) && visibleAttributes.has(node.name.getText(source)) && node.initializer) {
      if (ts.isStringLiteralLike(node.initializer)) addCandidate(node, node.initializer.text, `attribute:${node.name.getText(source)}`);
      else if (ts.isJsxExpression(node.initializer) && node.initializer.expression) {
        const text = messageText(node.initializer.expression);
        if (text !== null) addCandidate(node, text, `attribute:${node.name.getText(source)}`);
      }
    } else if (ts.isPropertyAssignment(node) && visibleProperties.has(propertyName(node.name, source))) {
      const text = messageText(node.initializer);
      if (text !== null) addCandidate(node, text, `property:${propertyName(node.name, source)}`);
    } else if (ts.isVariableDeclaration(node) && visibleProperties.has(propertyName(node.name, source)) && node.initializer) {
      const text = messageText(node.initializer);
      if (text !== null) addCandidate(node, text, `variable:${propertyName(node.name, source)}`);
    }

    if (ts.isCallExpression(node)) {
      const name = translationName(node.expression, source);
      if (name === "t" || name === "rich" || name === "enumLabel") addTranslation(node, name);
      if (/^(?:toast(?:\.(?:success|error|warning|info|message))?|show(?:Error|Success)Toast)$/.test(name)) {
        const text = node.arguments[0] ? messageText(node.arguments[0]) : null;
        if (text !== null) addCandidate(node, text, "toast");
      }
    }
    ts.forEachChild(node, visit);
  }
  visit(source);
  return { candidates, calls, literals, dependencies: [...dependencies] };
}

export function collectRouteCoverage(web) {
  const workspace = path.dirname(web);
  const catalog = JSON.parse(readFileSync(path.join(web, "confuse-upstream.json"), "utf8"));
  const aliases = JSON.parse(readFileSync(path.join(web, "confuse-aliases.json"), "utf8"));
  const parsed = new Map();

  function relative(file) {
    const srcPrefix = path.join(web, "src") + path.sep;
    const packagePrefix = path.join(workspace, "packages") + path.sep;
    if (file.startsWith(srcPrefix)) return file.slice(srcPrefix.length).replaceAll(path.sep, "/");
    if (file.startsWith(packagePrefix)) return "packages/" + file.slice(packagePrefix.length).replaceAll(path.sep, "/");
    return null;
  }

  function resolveModule(name, importer) {
    let base;
    if (Object.hasOwn(aliases, name)) base = path.resolve(web, aliases[name]);
    else if (name.startsWith("@/")) base = path.resolve(web, name.slice(2));
    else if (name.startsWith(".")) base = path.resolve(path.dirname(importer), name);
    else return null;
    return [
      ...(/\.[cm]?[jt]sx?$/.test(base) ? [base] : []),
      ...[".ts", ".tsx", ".mjs", ".js", "/index.ts", "/index.tsx", "/index.js"].map((extension) => base + extension),
    ].find((candidate) => existsSync(candidate)) ?? null;
  }

  function analyze(file) {
    if (parsed.has(file)) return parsed.get(file);
    const source = ts.createSourceFile(file, readFileSync(file, "utf8"), ts.ScriptTarget.Latest, true);
    const result = analyzeLocalizationFile(file, source);
    parsed.set(file, result);
    return result;
  }

  function reachable(entry) {
    const pending = [entry];
    const visited = new Set();
    while (pending.length) {
      const file = pending.pop();
      if (!file || visited.has(file) || !existsSync(file)) continue;
      visited.add(file);
      for (const dependency of analyze(file).dependencies) {
        const resolved = resolveModule(dependency, file);
        if (resolved) pending.push(resolved);
      }
    }
    return visited;
  }

  const routes = {};
  const allFiles = new Set();
  for (const owner of routeOwners) {
    const entry = path.join(web, "src/pages", owner.route);
    const files = reachable(entry);
    routes[owner.route] = [...files].map(relative).filter(Boolean).sort();
    for (const file of files) allFiles.add(file);
  }
  const surfaces = {};
  for (const surface of shellSurfaces) {
    const files = reachable(path.join(web, "src/pages", surface.route));
    surfaces[surface.route] = [...files].map(relative).filter(Boolean).sort();
    for (const file of files) allFiles.add(file);
  }

  const files = [];
  for (const file of [...allFiles].sort()) {
    const relativeName = relative(file);
    if (!relativeName) continue;
    const analysis = analyze(file);
    const infrastructure = relativeName === "confuse/DesktopLocale.tsx" || relativeName.startsWith("confuse/i18n/");
    files.push({
      file: relativeName,
      owners: infrastructure ? [] : ownersForStagedFile(relativeName),
      candidates: infrastructure ? [] : analysis.candidates,
      calls: infrastructure ? [] : analysis.calls,
      dependencies: analysis.dependencies,
    });
  }
  return { revision: catalog.revision, routes, surfaces, files };
}

export function evaluateRouteCoverage(closures, { catalogs, legacy }) {
  const errors = [];
  const unreviewed = [];
  const unowned = [];
  const dynamicCalls = [];
  const resolvedDynamicCalls = [];
  const usedIgnores = new Set();
  const ignoreRules = localizationDomains.flatMap((entry) =>
    (entry.coverage.reviewedIgnores ?? []).map((rule) => ({ ...rule, owner: entry.domain })));
  const dynamicRules = localizationDomains.flatMap((entry) => entry.coverage.dynamicKeys ?? []);

  function catalogFor(call, owners) {
    if (call.scopeDomain) return [catalogs[call.scopeDomain], catalogs.common].filter(Boolean);
    if (call.unscopedHook) return [legacy];
    if (owners.length === 1) return [catalogs[owners[0]], catalogs.common].filter(Boolean);
    return [legacy];
  }

  for (const file of closures.files) {
    const owner = file.owners.length === 1 ? file.owners[0] : null;
    for (const candidate of file.candidates) {
      const automatic = technicalIgnore(candidate.text);
      const reviewed = ignoreRules.find((rule) => rule.owner === owner && rule.file === file.file &&
        rule.text === candidate.text && (!rule.kind || rule.kind === candidate.kind));
      if (reviewed && !ignoreReasons.has(reviewed.reason)) {
        errors.push(`Invalid reviewed-ignore reason: ${reviewed.owner}/${reviewed.file}/${reviewed.text}`);
      }
      const reason = automatic ?? reviewed?.reason;
      if (reviewed) usedIgnores.add(reviewed);
      if (!reason) {
        const item = { ...candidate, file: file.file, owner };
        unreviewed.push(item);
        if (!owner) unowned.push(item);
      }
    }

    for (const call of file.calls) {
      if (call.dynamic) continue;
      const location = `${file.file}:${call.line}`;
      if (call.invalid) {
        errors.push(`${location}: ${call.invalid}`);
        continue;
      }
      const chain = catalogFor(call, file.owners);
      const sourcePlaceholders = [...new Set(call.forms.flatMap((form) =>
        [...form.matchAll(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g)].map((match) => match[1])))].sort();
      for (const form of call.forms) {
        const formPlaceholders = [...new Set([...form.matchAll(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g)].map((match) => match[1]))].sort();
        if (formPlaceholders.join("\0") !== sourcePlaceholders.join("\0")) {
          errors.push(`${location}: descriptor placeholder mismatch in ${call.api}`);
        }
      }
      if (!chain.some((catalog) => Object.hasOwn(catalog, call.key))) {
        errors.push(`${location}: missing ${call.api} source key ${call.key}`);
      } else {
        const translation = chain.find((catalog) => Object.hasOwn(catalog, call.key))[call.key];
        const translated = [...new Set([...translation.matchAll(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g)].map((match) => match[1]))].sort();
        if (translated.join("\0") !== sourcePlaceholders.join("\0")) {
          errors.push(`${location}: translated placeholder mismatch for ${call.key}`);
        }
      }
      if (call.substitutions && call.substitutions.join("\0") !== sourcePlaceholders.join("\0")) {
        errors.push(`${location}: call-site placeholder mismatch for ${call.key}`);
      }
    }
  }

  for (const rule of dynamicRules) {
    if (rule.catalogs === "legacy" && Object.keys(legacy).length === 0 && rule.domain && rule.expression) continue;
    const declaration = dynamicDeclarationKeys(rule, legacy);
    if (declaration.error) errors.push(declaration.error);
  }

  for (const file of closures.files) {
    for (const call of file.calls.filter((candidate) => candidate.dynamic)) {
      const owner = file.owners.length === 1 ? file.owners[0] : null;
      const rule = dynamicRules.find((candidate) => candidate.expression === call.dynamic &&
        (candidate.domain === owner || candidate.domain === "*" || candidate.domain === call.scopeDomain));
      const item = { file: file.file, line: call.line, owner, expression: call.dynamic };
      if (!rule) {
        dynamicCalls.push(item);
        continue;
      }
      const declaration = dynamicDeclarationKeys(rule, legacy);
      if (declaration.error) {
        dynamicCalls.push(item);
        continue;
      }
      const location = `${file.file}:${call.line}`;
      const chain = rule.catalogs === "legacy" ? [legacy] : catalogFor(call, file.owners);
      let valid = true;
      for (const key of declaration.keys) {
        const catalog = chain.find((candidate) => Object.hasOwn(candidate, key));
        if (!catalog) {
          errors.push(`${location}: dynamic key is not valid for ${call.scopeDomain ?? owner ?? "legacy"}: ${key}`);
          valid = false;
          continue;
        }
        const sourcePlaceholders = [...new Set([...key.matchAll(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g)].map((match) => match[1]))].sort();
        const translatedPlaceholders = [...new Set([...catalog[key].matchAll(/\{([A-Za-z_][A-Za-z0-9_]*)\}/g)].map((match) => match[1]))].sort();
        if (sourcePlaceholders.join("\0") !== translatedPlaceholders.join("\0")) {
          errors.push(`${location}: dynamic translated placeholder mismatch for ${key}`);
          valid = false;
        }
        if (sourcePlaceholders.length > 0 && call.substitutions === null) {
          errors.push(`${location}: dynamic call-site placeholders are not statically verifiable for ${key}`);
          valid = false;
        } else if (call.substitutions && call.substitutions.join("\0") !== sourcePlaceholders.join("\0")) {
          errors.push(`${location}: dynamic call-site placeholder mismatch for ${key}`);
          valid = false;
        }
      }
      if (valid) resolvedDynamicCalls.push({ ...item, keyCount: declaration.keys.length });
      else dynamicCalls.push(item);
    }
  }
  const closureFiles = new Set(closures.files.map((file) => file.file));
  for (const rule of ignoreRules) {
    if (closureFiles.has(rule.file) && !usedIgnores.has(rule)) {
      errors.push(`Stale reviewed-ignore: ${rule.owner}/${rule.file}/${rule.text}`);
    }
  }

  return { errors, unreviewed, unowned, dynamicCalls, resolvedDynamicCalls };
}
