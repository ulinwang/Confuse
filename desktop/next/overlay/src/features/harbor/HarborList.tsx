import { useMemo, useState } from "react";
import Link from "next/link";
import { SearchInput } from "@/src/components/design-system/SearchInput/SearchInput";
import { EmptyState } from "@/src/components/illustrations/EmptyState/EmptyState";
import { DataTable } from "@/src/components/table/data-table";
import { type LangfuseColumnDef } from "@/src/components/table/types";
import { Button } from "@/src/components/ui/button";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import { HarborError, HarborPage, Picker, RunStatus, agents, providers, routePart, searchState, states,
  useHarbor, useHarborRoute, useRunFormat, type Run } from "./shared";

export function HarborList() {
  const { t } = useDesktopLocale();
  const { router, project, root } = useHarborRoute();
  const { date, number } = useRunFormat();
  const q = routePart(router.query.q);
  const status = routePart(router.query.status);
  const provider = routePart(router.query.provider);
  const page = Math.min(100_000, Math.max(0, Number.parseInt(routePart(router.query.page), 10) || 0));
  const [search, setSearch] = useState<{ from: string; value: string }>();
  const result = useHarbor<{ runs: Run[]; more: boolean }>("harbor.list", { project, q, status, provider, page }, Boolean(project), 2200);
  const suffix = searchState(router.query);
  const columns = useMemo<LangfuseColumnDef<Run>[]>(() => [
    { accessorKey: "name", header: t("Run name"), isFlexWidth: true, cell: ({ row }) =>
      <Link className="block truncate font-medium underline-offset-4 hover:underline"
        href={root + "/" + row.original.id + suffix}>{row.original.name}</Link> },
    { accessorKey: "source", header: t("Task source"), size: 155 },
    { accessorKey: "status", header: t("Status"), size: 105, cell: ({ row }) => <RunStatus value={row.original.status} /> },
    { accessorKey: "provider", header: t("Environment"), size: 135, cell: ({ row }) => t(providers[row.original.provider]) },
    { accessorKey: "agent", header: t("Agent"), size: 105, cell: ({ row }) => t(agents[row.original.agent]) },
    { id: "progress", accessorKey: "result", header: t("Trials"), size: 85, cell: ({ row }) => {
      const run = row.original;
      return `${number(run.result?.stats.n_completed_trials ?? 0)} / ${number(run.result?.n_total_trials ?? run.taskCount * run.attempts)}`;
    } },
    { accessorKey: "createdAt", header: t("Created at"), size: 155, cell: ({ row }) => date(row.original.createdAt) },
  ], [date, number, root, suffix, t]);

  function update(fields: { q?: string; status?: string; provider?: string; page?: number }) {
    const next = { q, status, provider, ...fields, page: fields.page ? String(fields.page) : undefined };
    void router.replace(root + searchState(next), undefined, { shallow: true, scroll: false });
  }

  return (
    <HarborPage title="Harbor" actions={<div className="flex flex-wrap gap-2">
      <Button asChild variant="outline"><Link href={root + "/settings"}>{t("Sandbox settings")}</Link></Button>
      <Button asChild><Link href={root + "/new"}>{t("New Harbor run")}</Link></Button>
    </div>}>
      <div className="grid items-end gap-2 sm:grid-cols-[minmax(12rem,1fr)_minmax(8rem,12rem)_minmax(9rem,15rem)]">
        <SearchInput value={search?.from === q ? search.value : q} onChange={value => {
          setSearch({ from: q, value });
          if (!value && q) update({ q: "" });
        }} onSubmit={value => update({ q: value.trim() })} placeholder={t("Search Harbor runs")} />
        <Picker id="run-filter-status" label={t("Status")} value={status} onChange={value => update({ status: value })}
          options={[{ value: "", label: t("All statuses") }, ...Object.entries(states).map(([value, label]) => ({ value, label: t(label) }))]} />
        <Picker id="run-filter-provider" label={t("Environment")} value={provider} onChange={value => update({ provider: value })}
          options={[{ value: "", label: t("All environments") }, ...Object.entries(providers).map(([value, label]) => ({ value, label: t(label) }))]} />
      </div>
      {result.error ? <HarborError error={result.error} retry={result.refresh} /> : result.value?.runs.length === 0 ? (
        <EmptyState size="lg">
          <EmptyState.Title level="h2">{t(q || status || provider || page ? "No matching Harbor runs" : "No Harbor runs yet")}</EmptyState.Title>
          <EmptyState.Actions>{q || status || provider || page ?
            <Button variant="outline" onClick={() => { setSearch(undefined); update({ q: "", status: "", provider: "" }); }}>{t("Clear filters")}</Button> :
            <Button asChild><Link href={root + "/new"}>{t("New Harbor run")}</Link></Button>}
          </EmptyState.Actions>
        </EmptyState>
      ) : (
        <DataTable tableName="confuse-harbor-runs" columns={columns} hidePagination
          data={result.value ? { isLoading: false, isError: false, data: result.value.runs } : { isLoading: true, isError: false }} />
      )}
      {(page > 0 || result.value?.more) && <nav aria-label={t("Harbor run pages")} className="flex justify-end gap-2">
        <Button variant="outline" disabled={page <= 0} onClick={() => update({ page: page - 1 })}>{t("Previous")}</Button>
        <Button variant="outline" disabled={!result.value?.more} onClick={() => update({ page: page + 1 })}>{t("Next")}</Button>
      </nav>}
    </HarborPage>
  );
}
