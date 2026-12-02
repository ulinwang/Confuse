import { useEffect, useRef, useState } from "react";
import Head from "next/head";
import Link from "next/link";
import { useRouter } from "next/router";
import { ListFilter } from "@langfuse/icons";
import { ArrayParam, StringParam, useQueryParams } from "use-query-params";
import { Badge } from "@/src/components/design-system/Badge/Badge";
import { Checkbox } from "@/src/components/design-system/Checkbox/Checkbox";
import { SearchInput } from "@/src/components/design-system/SearchInput/SearchInput";
import { Tabs } from "@/src/components/design-system/Tabs/Tabs";
import { EmptyState } from "@/src/components/illustrations/EmptyState/EmptyState";
import Page from "@/src/components/layouts/Page";
import { Button } from "@/src/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/src/components/ui/card";
import { Popover, PopoverContent, PopoverTrigger } from "@/src/components/ui/popover";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/src/components/ui/select";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import { benchmarkCatalog, capabilitySchema, kindSchema, statusSchema } from "./catalog.mjs";
import { BookmarkButton, useBenchmarkFavorites, useBenchmarkLabels } from "./components";
import { benchmarkHref, filterBenchmarks, readBenchmarkQuery } from "./state.mjs";

const queryConfig = {
  q: StringParam, capability: ArrayParam, kind: StringParam,
  status: StringParam, sort: StringParam, view: StringParam,
};

export function BenchmarkListPage() {
  const { t, locale } = useDesktopLocale("benchmarks");
  const { capabilityLabel, kindLabel, statusLabel } = useBenchmarkLabels();
  const favorites = useBenchmarkFavorites();
  const { query: { projectId } } = useRouter();
  const [query, updateQuery] = useQueryParams(queryConfig, { updateType: "replaceIn" });
  const [draft, setDraft] = useState<string>();
  const tabsRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const composing = useRef(false);
  const state = readBenchmarkQuery(query);
  const q = draft ?? state.q;

  useEffect(() => {
    if (!composing.current && draft === state.q) setDraft(undefined);
  }, [draft, state.q]);

  function setSearch(value: string) {
    setDraft(value);
    if (!composing.current) updateQuery({ q: value || undefined });
  }

  function clearFilters(view = state.view) {
    setDraft("");
    updateQuery({
      q: undefined, capability: undefined, kind: undefined, status: undefined,
      sort: undefined, view: view === "favorites" ? view : undefined,
    });
  }

  const filterCount = state.capability.length + Number(Boolean(state.kind)) + Number(Boolean(state.status));
  const entries = filterBenchmarks(benchmarkCatalog.entries, { ...state, q }, favorites);
  const noFavorites = state.view === "favorites" && !benchmarkCatalog.entries.some((entry) => favorites.has(entry.id));
  const title = t("Benchmark Discovery");

  return (
    <Page scrollable headerProps={{ title }}>
      <Head><title>{`${title} | Langfuse`}</title></Head>
      <div className="@container mx-auto w-full max-w-7xl px-4 pt-3 pb-8 sm:px-5">
        <Tabs ref={tabsRef} value={state.view} onValueChange={(view) => updateQuery({ view: view === "favorites" ? view : undefined })}>
          <Tabs.List aria-label={t("Benchmark collection")} variant="underline" divider="line" layout="packed">
            <Tabs.Trigger value="all" label={t("All benchmarks")} />
            <Tabs.Trigger value="favorites" label={t("Favorites")} />
          </Tabs.List>
          <Tabs.Content value={state.view}>
            <div className="flex flex-wrap items-center gap-2 py-3">
              <div
                className="min-w-48 flex-1"
                onCompositionStart={() => { composing.current = true; }}
                onCompositionEnd={(event) => {
                  composing.current = false;
                  if (event.target instanceof HTMLInputElement) setSearch(event.target.value);
                }}
              >
                <SearchInput ref={searchRef} value={q} onChange={setSearch} onSubmit={setSearch} placeholder={t("Search benchmarks")} />
              </div>
              <Popover>
                <PopoverTrigger asChild>
                  <Button type="button" variant="outline" className="gap-1.5">
                    <ListFilter size="base" aria-hidden />
                    {t("Filters")}
                    {filterCount > 0 && <Badge size="sm" color="filled" text={String(filterCount)} />}
                  </Button>
                </PopoverTrigger>
                <PopoverContent align="end" aria-label={t("Filters")} className="bg-popover flex max-h-[min(30rem,80vh)] w-80 flex-col gap-4 overflow-y-auto p-4">
                  <fieldset className="grid grid-cols-2 gap-2.5">
                    <legend className="mb-2 text-sm font-medium">{t("Capability")}</legend>
                    {capabilitySchema.options.map((capability) => {
                      const label = capabilityLabel(capability);
                      const id = `benchmark-capability-${capability}`;
                      return (
                        <div key={capability} className="flex items-start gap-2 text-sm">
                          <Checkbox
                            id={id}
                            checked={state.capability.includes(capability)}
                            onCheckedChange={(checked) => updateQuery((latestQuery) => {
                              const selected = new Set(readBenchmarkQuery(latestQuery).capability);
                              if (checked) selected.add(capability);
                              else selected.delete(capability);
                              return { capability: selected.size ? [...selected] : undefined };
                            })}
                          />
                          <label className="cursor-pointer leading-tight" htmlFor={id}>{label}</label>
                        </div>
                      );
                    })}
                  </fieldset>
                  <div className="grid grid-cols-2 gap-2">
                    <div className="space-y-1.5">
                      <label className="text-sm font-medium" htmlFor="benchmark-kind">{t("Entry type")}</label>
                      <Select value={state.kind ?? "all"} onValueChange={(kind) => updateQuery({ kind: kind === "all" ? undefined : kind })}>
                        <SelectTrigger id="benchmark-kind" className="w-full"><SelectValue /></SelectTrigger>
                        <SelectContent>
                          <SelectItem value="all">{t("Any type")}</SelectItem>
                          {kindSchema.options.map((kind) => <SelectItem key={kind} value={kind}>{kindLabel(kind)}</SelectItem>)}
                        </SelectContent>
                      </Select>
                    </div>
                    <div className="space-y-1.5">
                      <label className="text-sm font-medium" htmlFor="benchmark-status">{t("Catalog status")}</label>
                      <Select value={state.status ?? "all"} onValueChange={(status) => updateQuery({ status: status === "all" ? undefined : status })}>
                        <SelectTrigger id="benchmark-status" className="w-full"><SelectValue /></SelectTrigger>
                        <SelectContent>
                          <SelectItem value="all">{t("Any status")}</SelectItem>
                          {statusSchema.options.map((status) => <SelectItem key={status} value={status}>{statusLabel(status)}</SelectItem>)}
                        </SelectContent>
                      </Select>
                    </div>
                  </div>
                  <Button type="button" variant="ghost" className="self-start" onClick={() => clearFilters()}>{t("Clear filters")}</Button>
                </PopoverContent>
              </Popover>
              <Select value={state.sort} onValueChange={(sort) => updateQuery({ sort: sort === "name" ? sort : undefined })}>
                <SelectTrigger aria-label={t("Sort benchmarks")} className="w-auto shrink-0"><SelectValue /></SelectTrigger>
                <SelectContent align="end">
                  <SelectItem value="recommended">{t("Recommended order")}</SelectItem>
                  <SelectItem value="name">{t("Name A–Z")}</SelectItem>
                </SelectContent>
              </Select>
            </div>

            <p role="status" className="text-muted-foreground mb-2 text-xs">
              {t({ one: "{count} benchmark", other: "{count} benchmarks" }, { count: entries.length })}
            </p>

            {entries.length > 0 ? (
              <ul className="grid grid-cols-1 gap-3 @min-[640px]:grid-cols-2 @min-[960px]:grid-cols-3" aria-label={t("Benchmark results")}>
                {entries.map((entry) => (
                  <li key={entry.id} className="min-w-0">
                    <Card className="hover:bg-accent/35 relative h-full transition-colors">
                      <Link
                        href={benchmarkHref(typeof projectId === "string" ? projectId : "", { ...state, q }, entry.id)}
                        aria-label={entry.name}
                        className="focus-visible:ring-ring flex h-full flex-col rounded-lg focus-visible:ring-2 focus-visible:ring-inset focus-visible:outline-none"
                      >
                        <CardHeader className="gap-1 space-y-0 pe-12 pb-2">
                          <CardTitle className="text-base leading-snug font-medium wrap-break-word">{entry.name}</CardTitle>
                          <div className="text-muted-foreground flex flex-wrap gap-x-2 text-xs leading-snug">
                            {entry.version && <span>{entry.version}</span>}
                            {entry.subset && <span>{entry.subset[locale]}</span>}
                            <span>{entry.maintainer}</span>
                          </div>
                        </CardHeader>
                        <CardContent className="flex flex-1 flex-col items-start gap-3">
                          <CardDescription className="leading-snug">{entry.summary[locale]}</CardDescription>
                          <div className="mt-auto flex flex-wrap gap-1.5">
                            <Badge text={capabilityLabel(entry.capability)} color="filled" size="md" />
                            {entry.kind !== "benchmark" && <Badge text={kindLabel(entry.kind)} size="md" />}
                            {entry.status === "baseline" && <Badge text={statusLabel(entry.status)} size="md" />}
                          </div>
                        </CardContent>
                      </Link>
                      <BookmarkButton
                        id={entry.id}
                        name={entry.name}
                        saved={favorites.has(entry.id)}
                        iconOnly
                        className="absolute end-2.5 top-2.5"
                        onRemoved={state.view === "favorites" ? () => {
                          tabsRef.current?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus();
                        } : undefined}
                      />
                    </Card>
                  </li>
                ))}
              </ul>
            ) : (
              <EmptyState size="lg">
                <EmptyState.Title level="h2">{noFavorites ? t("No saved benchmarks yet") : t("No matching benchmarks")}</EmptyState.Title>
                <EmptyState.Actions>
                  {noFavorites ? (
                    <Button type="button" variant="outline" onClick={() => clearFilters("all")}>{t("Browse all benchmarks")}</Button>
                  ) : (
                    <Button type="button" variant="outline" onClick={() => { clearFilters(); searchRef.current?.focus(); }}>
                      {t("Clear filters")}
                    </Button>
                  )}
                </EmptyState.Actions>
              </EmptyState>
            )}
          </Tabs.Content>
        </Tabs>
      </div>
    </Page>
  );
}
