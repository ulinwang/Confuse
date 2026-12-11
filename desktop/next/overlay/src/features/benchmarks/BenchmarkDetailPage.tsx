import Head from "next/head";
import Link from "next/link";
import { useRouter } from "next/router";
import { SquareArrowOutUpRight } from "@langfuse/icons";
import { toast } from "sonner";
import { Badge } from "@/src/components/design-system/Badge/Badge";
import { EmptyState } from "@/src/components/illustrations/EmptyState/EmptyState";
import Page from "@/src/components/layouts/Page";
import { Button } from "@/src/components/ui/button";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import { invoke } from "@/src/confuse/native";
import { benchmarkCatalog } from "./catalog.mjs";
import { BookmarkButton, useBenchmarkFavorites, useBenchmarkLabels } from "./components";
import { benchmarkHref, readBenchmarkQuery } from "./state.mjs";

const harborDatasetByBenchmark: Readonly<Record<string, string>> = {
  "terminal-bench": "terminal-bench/terminal-bench@5",
  "swe-bench-verified": "swe-bench/swe-bench-verified@2",
};

const availabilityLabels = {
  public: "Public evaluation data",
  partial: "Public subset or examples",
  results: "Published methodology and results",
  live: "Live results and methodology",
};

const sourceLabels = {
  website: "Project website",
  paper: "Research paper",
  dataset: "Dataset",
  leaderboard: "Leaderboard",
  adoption: "Adoption evidence",
};

export function BenchmarkDetailPage() {
  const { t, locale } = useDesktopLocale();
  const { capabilityLabel, kindLabel, statusLabel } = useBenchmarkLabels();
  const favorites = useBenchmarkFavorites();
  const { isReady, query } = useRouter();
  const { projectId, benchmarkId } = query;
  const entry = benchmarkCatalog.entries.find((item) => item.id === benchmarkId);
  const listTitle = t("Benchmark Discovery");
  const listHref = benchmarkHref(typeof projectId === "string" ? projectId : "", readBenchmarkQuery(query));
  const head = <Head><title>{`${entry?.name ?? listTitle} | Langfuse`}</title></Head>;

  if (!entry) {
    return (
      <Page scrollable headerProps={{ title: listTitle }}>
        {head}
        {(isReady || benchmarkId) && (
          <EmptyState size="lg">
            <EmptyState.Title level="h2">{t("Benchmark not found")}</EmptyState.Title>
            <EmptyState.Actions>
              <Button asChild variant="outline"><Link href={listHref}>{t("Back to benchmarks")}</Link></Button>
            </EmptyState.Actions>
          </EmptyState>
        )}
      </Page>
    );
  }

  const harborDataset = harborDatasetByBenchmark[entry.id];
  const facts = [
    { label: t("Maintainer"), value: entry.maintainer },
    { label: t("Benchmark version"), value: entry.version },
    { label: t("Evaluation split"), value: entry.subset?.[locale] },
    { label: t("Data availability"), value: t(availabilityLabels[entry.availability]) },
    { label: t("Evaluation size"), value: entry.size?.[locale] },
    { label: t("License"), value: entry.license?.[locale] },
  ];
  const researchedOn = new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeZone: "UTC" })
    .format(new Date(benchmarkCatalog.researchedOn));

  async function openSource(id: string, sourceIndex: number) {
    try {
      await invoke("desktop.open-benchmark-source", { benchmarkId: id, sourceIndex });
    } catch {
      toast.error(t("Could not open the benchmark source."));
    }
  }

  return (
    <Page scrollable headerProps={{
      title: entry.name,
      breadcrumb: [{ name: listTitle, href: listHref }, { name: entry.name }],
      actionButtonsRight: <div className="flex flex-wrap items-center gap-2">
        {harborDataset && typeof projectId === "string" && (
          <Button asChild>
            <Link href={{ pathname: `/project/${encodeURIComponent(projectId)}/harbor/new`, query: { dataset: harborDataset } }}>
              {t("Run in Harbor")}
            </Link>
          </Button>
        )}
        <BookmarkButton id={entry.id} name={entry.name} saved={favorites.has(entry.id)} />
      </div>,
    }}>
      {head}
      <div className="mx-auto w-full max-w-4xl space-y-6 px-4 py-5 sm:px-6 sm:py-7">
        <div className="space-y-3">
          <div className="flex flex-wrap gap-1.5">
            <Badge text={capabilityLabel(entry.capability)} color="filled" />
            <Badge text={kindLabel(entry.kind)} />
            <Badge text={statusLabel(entry.status)} />
          </div>
          <p className="text-base leading-relaxed">{entry.summary[locale]}</p>
        </div>

        <dl className="grid grid-cols-1 gap-x-6 gap-y-3 border-y py-4 text-sm sm:grid-cols-2">
          {facts.filter(({ value }) => value).map(({ label, value }) => (
            <div key={label} className="min-w-0">
              <dt className="text-muted-foreground">{label}</dt>
              <dd className="mt-0.5 wrap-break-word">{value}</dd>
            </div>
          ))}
        </dl>

        <section aria-labelledby="benchmark-method" className="space-y-3">
          <h2 id="benchmark-method" className="text-base font-medium">{t("How it is evaluated")}</h2>
          <dl className="space-y-3 text-sm leading-relaxed">
            <div><dt className="font-medium">{t("Task format")}</dt><dd className="text-muted-foreground">{entry.task[locale]}</dd></div>
            <div><dt className="font-medium">{t("Primary metric")}</dt><dd className="text-muted-foreground">{entry.metric[locale]}</dd></div>
            <div><dt className="font-medium">{t("When to use it")}</dt><dd className="text-muted-foreground">{entry.usage[locale]}</dd></div>
            <div><dt className="font-medium">{t("What to match when comparing")}</dt><dd className="text-muted-foreground">{entry.comparison[locale]}</dd></div>
          </dl>
        </section>

        <section aria-labelledby="benchmark-sources" className="space-y-2">
          <h2 id="benchmark-sources" className="text-base font-medium">{t("Benchmark sources")}</h2>
          <ul className="space-y-1">
            {entry.sources.map((source, index) => {
              const kind = t(sourceLabels[source.kind]);
              const name = t("{source} · {kind}", { source: source.name, kind });
              return (
                <li key={source.url}>
                  <Button variant="link" type="button" className="h-auto max-w-full gap-1.5 px-0 text-left whitespace-normal" onClick={() => void openSource(entry.id, index)}>
                    <span>{name}</span>
                    <SquareArrowOutUpRight size="sm" className="shrink-0" aria-hidden />
                    <span className="sr-only">{t("Opens in browser")}</span>
                  </Button>
                </li>
              );
            })}
          </ul>
          <p className="text-muted-foreground text-xs">
            {t("Catalog checked on {date}", { date: researchedOn })}
          </p>
        </section>
      </div>
    </Page>
  );
}
