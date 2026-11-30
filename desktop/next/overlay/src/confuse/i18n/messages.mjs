import { catalogDomains, catalogs } from "./catalog.mjs";

const placeholderPattern = /\{([A-Za-z_][A-Za-z0-9_]*)\}/g;
const missing = new Map();

function shouldCollectMissingKeys() {
  return typeof process !== "undefined" && process.env?.NODE_ENV !== "production";
}

function descriptor(message) {
  if (typeof message === "string") return { key: message, one: message, other: message };
  if (!message || typeof message.one !== "string" || typeof message.other !== "string") {
    throw new TypeError("A count message requires English one and other strings");
  }
  return { key: message.key ?? message.other, one: message.one, other: message.other };
}

function catalogChain(domain) {
  if (domain === undefined) return catalogDomains.map((name) => catalogs[name]);
  return [catalogs[domain], catalogs.common].filter(Boolean);
}

export function resolveMessageTemplate(locale, message, options = {}) {
  const source = descriptor(message);
  if (locale !== "zh-CN") {
    const count = options.substitutions?.count;
    return count !== undefined && Number(count) === 1 ? source.one : source.other;
  }
  for (const catalog of catalogChain(options.domain)) {
    if (Object.hasOwn(catalog, source.key)) return catalog[source.key];
  }
  if (options.collectMissing ?? shouldCollectMissingKeys()) {
    recordMissingKey(options.domain, source.key);
  }
  return source.other;
}

export function recordMissingKey(domain, key) {
  const owner = domain ?? "*";
  missing.set(`${owner}\0${key}`, { domain: owner, key });
}

export function getMissingKeys() {
  return [...missing.values()].sort((left, right) =>
    left.domain.localeCompare(right.domain) || left.key.localeCompare(right.key));
}

export function clearMissingKeys() {
  missing.clear();
}

export function formatMessage(template, substitutions = {}) {
  return template.replace(placeholderPattern, (match, name) =>
    Object.hasOwn(substitutions, name) && (typeof substitutions[name] === "string" || typeof substitutions[name] === "number")
      ? String(substitutions[name])
      : match);
}

export function formatRichMessage(template, substitutions = {}) {
  const parts = [];
  let offset = 0;
  for (const match of template.matchAll(placeholderPattern)) {
    if (match.index > offset) parts.push(template.slice(offset, match.index));
    const name = match[1];
    parts.push(Object.hasOwn(substitutions, name) ? substitutions[name] : match[0]);
    offset = match.index + match[0].length;
  }
  if (offset < template.length) parts.push(template.slice(offset));
  return parts;
}

export function translateMessage(locale, message, options = {}) {
  const template = resolveMessageTemplate(locale, message, options);
  return formatMessage(template, options.substitutions);
}

export function translateRichMessage(locale, message, options = {}) {
  const template = resolveMessageTemplate(locale, message, options);
  return formatRichMessage(template, options.substitutions);
}

export function translateEnumLabel(locale, domain, value, labels, options = {}) {
  if (!Object.hasOwn(labels, value)) return value;
  return translateMessage(locale, labels[value], { ...options, domain });
}

export function formatLocaleNumber(locale, value, options) {
  return new Intl.NumberFormat(locale, options).format(value);
}

export function formatLocaleDate(locale, value, options) {
  return new Intl.DateTimeFormat(locale, options).format(value);
}

export function formatLocaleRelativeTime(locale, value, options = {}) {
  const now = options.now ?? Date.now();
  const seconds = Math.round((new Date(value).getTime() - new Date(now).getTime()) / 1000);
  const divisions = [
    ["year", 31536000],
    ["month", 2592000],
    ["week", 604800],
    ["day", 86400],
    ["hour", 3600],
    ["minute", 60],
  ];
  const [unit, size] = divisions.find(([, size]) => Math.abs(seconds) >= size) ?? ["second", 1];
  const { now: _now, ...formatOptions } = options;
  return new Intl.RelativeTimeFormat(locale, { numeric: "auto", ...formatOptions })
    .format(Math.trunc(seconds / size), unit);
}

export function createLocaleHelpers(locale, options = {}) {
  const translateOptions = (substitutions) => ({ ...options, substitutions });
  return {
    t: (message, substitutions) => translateMessage(locale, message, translateOptions(substitutions)),
    rich: (message, substitutions) => translateRichMessage(locale, message, translateOptions(substitutions)),
    enumLabel: (value, labels, substitutions) =>
      translateEnumLabel(locale, options.domain, value, labels, translateOptions(substitutions)),
    formatNumber: (value, formatOptions) => formatLocaleNumber(locale, value, formatOptions),
    formatDate: (value, formatOptions) => formatLocaleDate(locale, value, formatOptions),
    formatRelativeTime: (value, formatOptions) => formatLocaleRelativeTime(locale, value, formatOptions),
  };
}
