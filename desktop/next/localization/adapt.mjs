import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { parseLocalizationSource } from "./route-coverage.mjs";

function patternRegex(pattern) {
  return new RegExp("^" + pattern.split("**").map((part) =>
    part.replace(/[|\\{}()[\]^$+?.]/g, "\\$&").replaceAll("*", "[^/]*")).join(".*") + "$");
}

export function matchesTarget(file, targets) {
  return targets.some((pattern) => patternRegex(pattern).test(file));
}

export function createAdapterContext({ src, domain, targets, fallbackTargets = [], exclusiveTargets = [] }) {
  const files = new Set();
  const sourceKeys = new Set();
  let replacements = 0;

  function resolve(file) {
    const normalized = path.posix.normalize(file);
    const owned = matchesTarget(normalized, targets) ||
      (matchesTarget(normalized, fallbackTargets) && !matchesTarget(normalized, exclusiveTargets));
    if (normalized.startsWith("../") || path.posix.isAbsolute(normalized) || !owned) {
      throw new Error(`${domain} adapter target is outside its registry ownership: ${file}`);
    }
    const base = normalized.startsWith("packages/") ? path.resolve(src, "../..") : src;
    const absolute = path.join(base, ...normalized.split("/"));
    files.add(normalized);
    return absolute;
  }

  function read(file) {
    return readFileSync(resolve(file), "utf8");
  }

  function hasExactSourceKey(source, key) {
    const escaped = key.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    return parseLocalizationSource(`${domain}-source.tsx`, source).literals.includes(key) ||
      source.trim() === key || new RegExp(`(?:^|>)\\s*${escaped}\\s*(?=<|\\{|$)`).test(source);
  }

  function recordSourceKeys(source, after, allowedSourceKeys = []) {
    for (const call of parseLocalizationSource(`${domain}-adapted.tsx`, after).calls) {
      if (call.invalid) throw new Error(`${domain} adaptation ${call.invalid}`);
      if (call.dynamic || typeof call.key !== "string") continue;
      if (!hasExactSourceKey(source, call.key) && !allowedSourceKeys.includes(call.key)) {
        throw new Error(`${domain} adaptation introduced a translation key absent from its source: ${call.key}`);
      }
      sourceKeys.add(call.key);
    }
  }

  function replace(file, before, after, options = {}) {
    const absolute = resolve(file);
    const original = readFileSync(absolute, "utf8");
    if (original.indexOf(before) === -1 || original.indexOf(before) !== original.lastIndexOf(before)) {
      throw new Error(`Langfuse source adaptation did not match once in ${file}`);
    }
    recordSourceKeys(original, after, options.allowSourceKeys);
    writeFileSync(absolute, original.replace(before, after));
    replacements += 1;
  }

  function replaceAll(file, before, after, expectedCount) {
    const absolute = resolve(file);
    const original = readFileSync(absolute, "utf8");
    const count = original.split(before).length - 1;
    if (count === 0 || (expectedCount !== undefined && count !== expectedCount)) {
      throw new Error(`Langfuse source adaptation matched ${count} times in ${file}; expected ${expectedCount ?? "at least one"}`);
    }
    recordSourceKeys(original, after);
    writeFileSync(absolute, original.replaceAll(before, after));
    replacements += count;
  }

  function prependImport(file, declaration = 'import { useDesktopLocale } from "@/src/confuse/DesktopLocale";') {
    const absolute = resolve(file);
    const original = readFileSync(absolute, "utf8");
    if (original.includes(declaration)) throw new Error(`Import already exists in ${file}`);
    const firstImport = original.indexOf("import ");
    if (firstImport === -1) throw new Error(`Missing import in ${file}`);
    writeFileSync(absolute, original.slice(0, firstImport) + declaration + "\n" + original.slice(firstImport));
    replacements += 1;
  }

  function localeHook(file) {
    prependImport(file);
  }

  function markStaticTitle(file, title) {
    replaceAll(file, `title: "${title}"`, `title: "${title}", translateTitle: true, translationDomain: "${domain}"`);
  }

  return {
    domain,
    read,
    replace,
    replaceAll,
    prependImport,
    localeHook,
    markStaticTitle,
    report: () => ({ domain, files: [...files].sort(), sourceKeys: [...sourceKeys].sort(), replacements }),
  };
}
