import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";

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
    return source.includes(JSON.stringify(key)) || source.includes(`'${key}'`) ||
      source.trim() === key || new RegExp(`(?:^|>)\\s*${escaped}\\s*(?=<|\\{|$)`).test(source);
  }

  function recordSourceKeys(before, after, allowedSourceKeys = []) {
    for (const match of after.matchAll(/\bt\(\s*["']([^"']+)["']/g)) {
      if (!hasExactSourceKey(before, match[1]) && !allowedSourceKeys.includes(match[1])) {
        throw new Error(`${domain} adaptation introduced a translation key absent from its source: ${match[1]}`);
      }
      sourceKeys.add(match[1]);
    }
  }

  function replace(file, before, after, options = {}) {
    const absolute = resolve(file);
    const original = readFileSync(absolute, "utf8");
    if (original.indexOf(before) === -1 || original.indexOf(before) !== original.lastIndexOf(before)) {
      throw new Error(`Langfuse source adaptation did not match once in ${file}`);
    }
    recordSourceKeys(before, after, options.allowSourceKeys);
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
    recordSourceKeys(before, after);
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
