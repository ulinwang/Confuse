const APP_SCHEME = "confuse-ui:";
const APP_HOST = "workspace";

function validSegment(part) {
  return part.length > 0 && part !== "." && part !== ".." && !/[\\\u0000-\u001f\u007f]/.test(part);
}

function segments(pathname) {
  if (!pathname.startsWith("/") || pathname.length > 8_192) return null;
  try {
    const parts = pathname.split("/").slice(1).filter((part, index, all) => part || index < all.length - 1);
    const decoded = parts.map(part => decodeURIComponent(part));
    return decoded.every(validSegment) ? decoded : null;
  } catch {
    return null;
  }
}

function pageMatcher(entry) {
  const pattern = entry.replace(/\.(?:tsx?|jsx?)$/, "").replace(/(^|\/)index$/, "").split("/").filter(Boolean);
  return parts => {
    for (let i = 0; i < pattern.length; i++) {
      if (pattern[i].startsWith("[[...")) return true;
      if (pattern[i].startsWith("[...")) return parts.length > i;
      if (parts[i] === undefined || (!pattern[i].startsWith("[") && parts[i] !== pattern[i])) return false;
    }
    return parts.length === pattern.length;
  };
}

function workspacePages(catalog) {
  return Object.keys({ ...catalog.entries, ...catalog.desktopEntries }).filter(entry => !entry.startsWith("_"));
}

function workspacePaths(catalog, buildId) {
  const pages = workspacePages(catalog).map(pageMatcher);
  const publicAssets = new Set(catalog.publicAssets);
  function matchesPage(parts) {
    if (!pages.some(match => match(parts))) return false;
    return parts.every((part, index) => {
      if (!part.includes("/")) return true;
      if (index !== 3 || parts[0] !== "project") return false;
      // The SDK may use a URL or another opaque value as its Session ID.
      if (parts[2] === "sessions") return parts.length === 4;
      return ["prompts", "skills"].includes(parts[2]) && part.split("/").every(validSegment);
    });
  }
  return {
    page(pathname) {
      const parts = segments(pathname);
      return parts !== null && (parts.length === 0 || matchesPage(parts));
    },
    render(pathname) {
      if (this.page(pathname)) return true;
      const parts = segments(pathname);
      if (!parts) return false;
      if (parts.every(part => !part.includes("/")) && publicAssets.has(parts.join("/"))) return true;
      if (parts[0] !== "_next") return false;
      if (parts[1] === "static" && parts.length > 2) {
        return parts.slice(2).every(part => /^[a-zA-Z0-9._~\[\]@()+-]+$/.test(part));
      }
      if (parts[1] !== "data" || parts[2] !== buildId || !parts.at(-1)?.endsWith(".json")) return false;
      const dataPage = parts.slice(3);
      if (dataPage.length === 0) return false;
      dataPage[dataPage.length - 1] = dataPage.at(-1).slice(0, -5);
      if (!validSegment(dataPage.at(-1))) return false;
      return dataPage.join("/") === "index" || matchesPage(dataPage);
    },
  };
}

function appUrl(url) {
  try {
    const parsed = new URL(url);
    if (parsed.protocol === APP_SCHEME && parsed.host === APP_HOST && !parsed.username && !parsed.password) return parsed;
  } catch {}
  return null;
}

function mediaGrant(pathname) {
  return /^\/api\/confuse\/media\/([a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12})$/.exec(pathname)?.[1] ?? null;
}

function exportGrant(pathname) {
  return /^\/api\/confuse\/batch-export\/([a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12})$/.exec(pathname)?.[1] ?? null;
}

function benchmarkSource(catalog, payload) {
  const { benchmarkId, sourceIndex } = payload ?? {};
  const sources = catalog.benchmarkSources ?? {};
  if (typeof benchmarkId !== "string" || !Object.hasOwn(sources, benchmarkId) ||
      !Number.isSafeInteger(sourceIndex) || sourceIndex < 0) return null;
  const value = sources[benchmarkId][sourceIndex];
  const url = typeof value === "string" ? URL.parse(value) : null;
  return url?.protocol === "https:" && !url.username && !url.password ? url.href : null;
}

module.exports = { appUrl, benchmarkSource, exportGrant, mediaGrant, workspacePages, workspacePaths };
