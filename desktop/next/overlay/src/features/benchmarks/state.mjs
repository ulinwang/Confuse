import { benchmarkIdSchema, capabilitySchema, kindSchema, statusSchema } from "./catalog.mjs";

const collator = new Intl.Collator("en", { numeric: true, sensitivity: "base" });
const recommendedOrder = { current: 0, baseline: 1 };

function single(value) {
  return typeof value === "string" ? value : undefined;
}

export function readBenchmarkQuery(query) {
  const capabilities = new Set([query.capability].flat());
  return {
    q: single(query.q) ?? "",
    capability: capabilitySchema.options.filter((id) => capabilities.has(id)),
    kind: kindSchema.safeParse(single(query.kind)).data,
    status: statusSchema.safeParse(single(query.status)).data,
    sort: query.sort === "name" ? "name" : "recommended",
    view: query.view === "favorites" ? "favorites" : "all",
  };
}

export function benchmarkQueryParams(state) {
  return {
    ...(state.q && { q: state.q }),
    ...(state.capability.length > 0 && { capability: state.capability }),
    ...(state.kind && { kind: state.kind }),
    ...(state.status && { status: state.status }),
    ...(state.sort === "name" && { sort: state.sort }),
    ...(state.view === "favorites" && { view: state.view }),
  };
}

export function benchmarkHref(projectId, state, benchmarkId) {
  const root = `/project/${encodeURIComponent(projectId)}/benchmarks`;
  const pathname = benchmarkId ? `${root}/${encodeURIComponent(benchmarkId)}` : root;
  const search = new URLSearchParams();
  for (const [key, values] of Object.entries(benchmarkQueryParams(state))) {
    for (const value of [values].flat()) search.append(key, value);
  }
  return search.size ? `${pathname}?${search}` : pathname;
}

function searchForm(text) {
  return text.normalize("NFKC").toLowerCase().replace(/[\p{Pd}\u2212]+/gu, "");
}

export function filterBenchmarks(entries, state, favorites) {
  const tokens = searchForm(state.q).split(/\s+/u).filter(Boolean);
  return entries.filter((entry) => {
    if (state.view === "favorites" && !favorites.has(entry.id)) return false;
    if (state.capability.length && !state.capability.includes(entry.capability)) return false;
    if (state.kind && state.kind !== entry.kind) return false;
    if (state.status && state.status !== entry.status) return false;
    if (!tokens.length) return true;
    const description = [
      entry.name, entry.id, entry.version, entry.maintainer, ...entry.aliases,
      ...Object.values(entry.summary), ...Object.values(entry.subset ?? {}),
    ].join(" ");
    const searchable = searchForm(description);
    return tokens.every((token) => searchable.includes(token));
  }).sort(state.sort === "name"
    ? (a, b) => collator.compare(a.name, b.name)
    : (a, b) => recommendedOrder[a.status] - recommendedOrder[b.status]);
}

export const favoritesStorageKey = "confuse.benchmarks.favorites.v1";
export const emptyFavoriteIds = new Set();

function parseFavorites(raw) {
  try {
    const saved = JSON.parse(raw);
    if (Array.isArray(saved)) {
      return new Set(saved.filter((id) => benchmarkIdSchema.safeParse(id).success));
    }
  } catch {}
  return emptyFavoriteIds;
}

export function createBenchmarkFavorites(getStorage) {
  const listeners = new Set();
  let previousRaw;
  let snapshot = emptyFavoriteIds;

  return {
    getSnapshot() {
      try {
        const raw = getStorage().getItem(favoritesStorageKey);
        if (raw !== previousRaw) {
          previousRaw = raw;
          snapshot = parseFavorites(raw);
        }
      } catch {}
      return snapshot;
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    toggle(id) {
      benchmarkIdSchema.parse(id);
      const storage = getStorage();
      const next = new Set(parseFavorites(storage.getItem(favoritesStorageKey)));
      if (!next.delete(id)) next.add(id);
      storage.setItem(favoritesStorageKey, JSON.stringify([...next]));
      for (const listener of listeners) listener();
    },
  };
}
