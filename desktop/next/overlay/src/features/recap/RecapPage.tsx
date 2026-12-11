import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import Head from "next/head";
import Link from "next/link";
import { useRouter } from "next/router";
import { useEffect, useRef, useState, type Ref } from "react";
import { Badge } from "@/src/components/design-system/Badge/Badge";
import { Tabs } from "@/src/components/design-system/Tabs/Tabs";
import Page from "@/src/components/layouts/Page";
import { Button } from "@/src/components/ui/button";
import { Card, CardContent, CardFooter, CardHeader } from "@/src/components/ui/card";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/src/components/ui/select";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import { invoke } from "@/src/confuse/native";
import { getPromptDetailHref } from "@/src/features/prompts/utils";

type Kind = "prompt" | "skill" | "advice";
type View = "pending" | "task-set";
type Decision = "accept" | "dismiss";
type Asset = { kind: "prompt" | "skill"; id: string; name: string; version: number; available: boolean };
type Evidence = { traceId: string; source: string; summary: string };
type RecapCard = {
  id: string; revision: string; kind: Kind; title: string; description: string; content: string | null;
  status: "pending" | "accepted" | "dismissed"; before: string | null; after: string | null;
  pattern: string | null; evidenceCount: number; evidence: Evidence[]; asset: Asset | null;
};
type Run = {
  status: "queued" | "running" | "succeeded" | "failed";
  providerId: string; connectionName: string | null; model: string | null;
  totalTraces: number; checkedTraces: number; analyzedTraces: number; cardsCreated: number;
  error: "request-failed" | "connection-unavailable" | "connection-changed" | "invalid-response" | "storage" | null;
};
type State = {
  providerId: string | null; providers: { id: string; name: string; model: string }[];
  run: Run | null; cardsRevision: string | null; nextWeeklyAt: string | null; nextRetryAt: string | null; pendingCount: number;
};
type CardPage = { items: RecapCard[]; nextCursor: string | null };

const cardLabels = { prompt: "Frequent Prompt", skill: "Skill", advice: "Advice" } as const;
const runLabels = { queued: "Recap queued", running: "Reviewing traces", succeeded: "Recap complete", failed: "Recap failed" } as const;
const runErrors = {
  "connection-unavailable": "Choose an available model connection and try again.",
  "connection-changed": "The model connection changed during Recap. Retry with the updated connection.",
  "request-failed": "The model request failed. Try again.",
  "invalid-response": "The model returned an invalid recap. Try again.",
  storage: "Confuse could not save the recap. Try again.",
} as const;

export function RecapPage() {
  const router = useRouter();
  const { t } = useDesktopLocale();
  const project = typeof router.query.projectId === "string" ? router.query.projectId : undefined;
  const view = router.query.view === "task-set" ? "task-set" : "pending";
  const title = t("Recap");
  return (
    <Page scrollable headerProps={{ title }}>
      <Head><title>{`${title} | Confuse`}</title></Head>
      {router.isReady && project && (
        <Workspace key={project} project={project} view={view} onViewChange={(next) => {
          const path = `/project/${encodeURIComponent(project)}/recap`;
          void router.replace(next === "task-set" ? `${path}?view=task-set` : path, undefined, { shallow: true });
        }} />
      )}
    </Page>
  );
}

function Workspace({ project, view, onViewChange }: { project: string; view: View; onViewChange: (view: View) => void }) {
  const { t } = useDesktopLocale();
  const queryClient = useQueryClient();
  const state = useQuery({
    queryKey: ["recap-state", project], queryFn: () => invoke<State>("recap.state", { project }),
    refetchInterval: 2_000, refetchIntervalInBackground: true,
  });
  const listing = useInfiniteQuery({
    queryKey: ["recap-cards", project, view],
    enabled: Boolean(state.data?.providerId),
    ...(view === "task-set" && { refetchOnMount: "always" as const }),
    initialPageParam: null as string | null,
    queryFn: ({ pageParam }) => invoke<CardPage>("recap.list", { project, view, cursor: pageParam }),
    getNextPageParam: (page) => page.nextCursor ?? undefined,
  });
  const [position, setPosition] = useState<{ index: number; card?: RecapCard }>({ index: 0 });
  const [focus, setFocus] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [saved, setSaved] = useState<RecapCard>();
  const heading = useRef<HTMLHeadingElement>(null);
  const cards = listing.data?.pages.flatMap((page) => page.items) ?? [];
  const positionIndex = cards.findIndex((card) => card.id === position.card?.id);
  const activeIndex = positionIndex >= 0 ? positionIndex : Math.min(position.index, Math.max(0, cards.length - 1));
  const displaced = view === "pending" && Boolean(position.card && listing.hasNextPage) && positionIndex === -1;
  const anchor = useQuery({
    queryKey: ["recap-card", project, position.card?.id, state.data?.cardsRevision],
    enabled: displaced,
    queryFn: async () => (await invoke<CardPage>("recap.list", { project, view: "pending", cardId: position.card?.id })).items[0] ?? null,
  });
  const restoring = displaced && !listing.isFetchNextPageError && (anchor.isPending || Boolean(anchor.data));
  const current = restoring ? anchor.data ?? position.card : cards[activeIndex];
  const cardsRevision = state.data?.cardsRevision;
  const { fetchNextPage, isFetching } = listing;

  useEffect(() => {
    if (cardsRevision) void queryClient.invalidateQueries({ queryKey: ["recap-cards", project, "pending"] });
  }, [cardsRevision, project, queryClient]);

  useEffect(() => {
    if (restoring && anchor.data && !isFetching) void fetchNextPage({ cancelRefetch: false });
  }, [restoring, anchor.data, isFetching, fetchNextPage]);

  useEffect(() => {
    if (view !== "pending" || restoring || !current) return;
    setPosition((previous) => previous.card === current && previous.index === activeIndex
      ? previous : { card: current, index: activeIndex });
  }, [activeIndex, current, restoring, view]);

  useEffect(() => {
    if (focus > 0) heading.current?.focus();
  }, [focus]);

  async function action(errorLabel: string, perform: () => Promise<void>) {
    setBusy(true);
    setError("");
    try { await perform(); }
    catch (failure) {
      const message = failure instanceof Error ? failure.message : "";
      if (message.includes("Recap card changed")) {
        setError("This card changed. Review the updated draft before accepting.");
        await listing.refetch();
        setFocus((turn) => turn + 1);
      } else {
        setError(message.includes("Recap evidence changed")
          ? "Some source traces changed. Run Recap again to refresh the evidence." : errorLabel);
      }
    }
    finally { setBusy(false); }
  }

  function configure(providerId: string) {
    void action("Could not save the Recap model.", async () => {
      const result = await invoke<State>("recap.configure", { project, providerId });
      queryClient.setQueryData(["recap-state", project], result);
    });
  }

  function runNow() {
    void action("Could not queue Recap.", async () => {
      await invoke("recap.run", { project });
      await state.refetch();
    });
  }

  function decide(card: RecapCard, decision: Decision) {
    void action("Could not save this decision. Try again.", async () => {
      const result = await invoke<RecapCard>("recap.decide", { project, cardId: card.id, revision: card.revision, decision });
      setSaved(result.status === "accepted" ? result : undefined);
      await Promise.all([queryClient.invalidateQueries({ queryKey: ["recap-cards", project] }), state.refetch()]);
      setPosition({ index: activeIndex });
      setFocus((turn) => turn + 1);
    });
  }

  function go(delta: number) {
    void action("Could not load more recap cards.", async () => {
      const index = activeIndex + delta;
      let next: RecapCard | undefined = cards[index];
      if (!next && listing.hasNextPage && !isFetching) {
        const page = await fetchNextPage({ cancelRefetch: false });
        if (page.isError) throw page.error;
        next = page.data?.pages.flatMap((part) => part.items)[index];
      }
      if (next) {
        setPosition({ card: next, index });
        setFocus((turn) => turn + 1);
      }
    });
  }

  const queryError = state.isError || listing.isError || (displaced && anchor.isError);
  const empty = !state.data?.providerId || listing.isPending;
  return (
    <div className="mx-auto w-full max-w-4xl space-y-5 px-4 pb-10 pt-4 sm:px-6">
      {state.data && <RunControls project={project} state={state.data} busy={busy} onConfigure={configure} onRun={runNow} />}
      {state.isPending && <p role="status" className="text-sm text-muted-foreground">{t("Loading…")}</p>}
      {queryError && <p role="alert" className="text-sm text-destructive">{t("Could not load Recap.")}</p>}
      {error && <p role="alert" className="text-sm text-destructive">{t(error)}</p>}
      {state.data?.providerId && (
        <Tabs value={view} onValueChange={(value) => onViewChange(value === "task-set" ? "task-set" : "pending")}>
          <Tabs.List aria-label={t("Recap")} variant="underline" divider="line" layout="packed">
            <Tabs.Trigger value="pending" label={t("Awaiting review")} />
            <Tabs.Trigger value="task-set" label={t("Task Set")} />
          </Tabs.List>
          <Tabs.Content value="pending">
            <div className="mt-5 space-y-4">
              <div className="flex min-h-6 flex-wrap items-center justify-between gap-2 text-sm text-muted-foreground">
                <span>{t("{count} awaiting review", { count: String(state.data.pendingCount) })}</span>
                {saved && <span role="status" className="flex flex-wrap items-center gap-2">
                  {t(saved.kind === "skill" ? "Saved to Skills" : "Saved to Task Set")}
                  {saved.asset && <AssetLink asset={saved.asset} project={project} />}
                </span>}
              </div>
              {empty && <p role="status" className="text-sm text-muted-foreground">{t("Loading…")}</p>}
              {current ? (
                <div className="relative isolate pb-3">
                  {(cards.length > 2 || listing.hasNextPage) && <Card aria-hidden="true" className="pointer-events-none absolute inset-x-4 bottom-0 top-4 z-0 bg-muted shadow-none" />}
                  {cards.length > 1 && <Card aria-hidden="true" className="pointer-events-none absolute inset-x-2 bottom-1.5 top-2 z-0 bg-muted shadow-none" />}
                  <ReviewCard key={`${current.id}:${current.revision}`} card={current} project={project} heading={heading} busy={busy || restoring}
                    previous={activeIndex > 0} next={activeIndex + 1 < cards.length || Boolean(listing.hasNextPage && !isFetching)} onMove={go} onDecide={decide} />
                </div>
              ) : !empty && <h2 tabIndex={-1} ref={heading} className="text-sm text-muted-foreground">{t("No cards awaiting review.")}</h2>}
            </div>
          </Tabs.Content>
          <Tabs.Content value="task-set">
            <div className="mt-5 space-y-3">
              {empty && <p role="status" className="text-sm text-muted-foreground">{t("Loading…")}</p>}
              {!empty && cards.length === 0 && <p className="text-sm text-muted-foreground">{t("Accepted prompts and advice appear here.")}</p>}
              {cards.map((card) => (
                <Card key={card.id}>
                  <CardHeader>
                    <Badge size="sm" className="self-start" text={t(cardLabels[card.kind])} />
                    <h2 className="break-words text-base font-semibold">{card.title}</h2>
                    <p className="break-words text-sm text-muted-foreground">{card.description}</p>
                  </CardHeader>
                  <CardContent className="space-y-4">
                    {card.kind === "advice" && <AdviceExample card={card} />}
                    {card.asset && <AssetLink asset={card.asset} project={project} />}
                    <EvidenceList project={project} card={card} />
                  </CardContent>
                </Card>
              ))}
              {listing.hasNextPage && <Button variant="outline" disabled={listing.isFetchingNextPage} onClick={() => void listing.fetchNextPage()}>{t("Load more")}</Button>}
            </div>
          </Tabs.Content>
        </Tabs>
      )}
    </div>
  );
}

function RunControls({ project, state, busy, onConfigure, onRun }: {
  project: string; state: State; busy: boolean; onConfigure: (id: string) => void; onRun: () => void;
}) {
  const { locale, t } = useDesktopLocale();
  const [choice, setChoice] = useState<string>();
  const selected = state.providers.find((provider) => provider.id === state.providerId);
  const candidate = choice ?? selected?.id ?? "";
  const run = state.run;
  const running = run?.status === "running" || run?.status === "queued";
  const activeConnection = run?.connectionName && run.model
    ? { name: run.connectionName, model: run.model }
    : state.providers.find((provider) => provider.id === run?.providerId);
  const nextRunAt = state.nextRetryAt ?? state.nextWeeklyAt;
  const settingsHref = `/project/${encodeURIComponent(project)}/settings/llm-connections`;
  const modelPicker = (
    <div className="space-y-3">
      <p className="text-sm text-muted-foreground">{t("Trace excerpts are sent to the model you select.")}</p>
      {state.providers.length ? (
        <div className="flex flex-wrap items-end gap-2">
          <div className="min-w-52 flex-1 space-y-1.5 sm:max-w-sm">
            <label htmlFor="recap-model" className="text-sm font-medium">{t("Recap model")}</label>
            <Select value={candidate} onValueChange={setChoice}>
              <SelectTrigger id="recap-model"><SelectValue placeholder={t("Choose a model connection")} /></SelectTrigger>
              <SelectContent>{state.providers.map((provider) => (
                <SelectItem key={provider.id} value={provider.id}>{provider.name} · {provider.model}</SelectItem>
              ))}</SelectContent>
            </Select>
          </div>
          <Button disabled={busy || !candidate || candidate === state.providerId} onClick={() => onConfigure(candidate)}>
            {t(state.providerId ? "Save model" : "Enable Recap")}
          </Button>
        </div>
      ) : <Link className="text-sm font-medium underline" href={settingsHref}>{t("Configure a model connection")}</Link>}
    </div>
  );
  if (!state.providerId) return <Card><CardHeader>{modelPicker}</CardHeader></Card>;

  return (
    <Card>
      <CardContent className="space-y-3 pt-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div role="status" className="space-y-1">
            {run && <p className="text-sm font-semibold">{t(runLabels[run.status])}</p>}
            {running && activeConnection && (
              <p className="break-words text-sm text-muted-foreground">{t("Current run uses {connection} · {model}", { connection: activeConnection.name, model: activeConnection.model })}</p>
            )}
            {run?.status === "running" && (
              <p className="text-sm text-muted-foreground">{t("{checked} of {total} traces checked", { checked: String(run.checkedTraces), total: String(run.totalTraces) })}</p>
            )}
            {run?.status === "succeeded" && (
              <p className="text-sm text-muted-foreground">{t("{count} traces checked · {cards} new cards", { count: String(run.checkedTraces), cards: String(run.cardsCreated) })}</p>
            )}
            {run?.status === "failed" && <p className="text-sm text-destructive">{t(runErrors[run.error ?? "storage"] ?? runErrors.storage)}</p>}
          </div>
          <Button disabled={busy || running || !selected} onClick={onRun}>{t(run?.status === "failed" ? "Retry" : "Run Recap")}</Button>
        </div>
        {running && <p className="text-sm text-muted-foreground">{t("Saved model changes take effect on the next recap.")}</p>}
        {nextRunAt && <p className="text-sm text-muted-foreground">
          {t(state.nextRetryAt ? "Next Recap retry {date}" : "Next weekly recap {date}", { date: new Date(nextRunAt).toLocaleString(locale, { dateStyle: "medium", timeStyle: "short" }) })}
        </p>}
        <details className="space-y-2" open={selected ? undefined : true}>
          <summary className="w-fit cursor-pointer text-sm font-medium">{t("Recap model")}{selected && ` · ${selected.name}`}</summary>
          {modelPicker}
        </details>
      </CardContent>
    </Card>
  );
}

function ReviewCard({ card, project, heading, busy, previous, next, onMove, onDecide }: {
  card: RecapCard; project: string; heading: Ref<HTMLHeadingElement>; busy: boolean; previous: boolean; next: boolean;
  onMove: (delta: number) => void; onDecide: (card: RecapCard, decision: Decision) => void;
}) {
  const { t } = useDesktopLocale();
  const [back, setBack] = useState(false);
  const skill = card.kind === "skill";
  return (
    <Card className="relative z-10" data-recap-card={card.kind}>
      <CardHeader className="space-y-2 px-5">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <Badge size="sm" text={t(cardLabels[card.kind])} />
          {skill && <Button size="sm" variant="outline" aria-pressed={back} aria-controls="recap-skill-side" onClick={() => setBack(!back)}>
            {t(back ? "Show Skill" : "Show patterns")}
          </Button>}
        </div>
        <h2 tabIndex={-1} ref={heading} className="break-words text-xl font-semibold">{card.title}</h2>
        <p className="break-words text-sm text-muted-foreground">{card.description}</p>
      </CardHeader>
      <CardContent className="space-y-4 px-5">
        {card.kind === "prompt" && <><Snippet label={t("Reusable prompt")} content={card.content} /><EvidenceList card={card} project={project} /></>}
        {skill && <div id="recap-skill-side" className="space-y-3">
          {back ? <><h3 className="text-sm font-medium">{card.pattern}</h3><EvidenceList card={card} project={project} /></>
            : <Snippet label="SKILL.md" content={card.content} />}
        </div>}
        {card.kind === "advice" && <><AdviceExample card={card} /><EvidenceList card={card} project={project} /></>}
      </CardContent>
      <CardFooter className="flex-wrap justify-between gap-2 border-t px-5 py-3">
        <div className="flex flex-wrap gap-2">
          <Button size="sm" variant="ghost" disabled={busy || !previous} onClick={() => onMove(-1)}>{t("Previous card")}</Button>
          <Button size="sm" variant="ghost" disabled={busy || !next} onClick={() => onMove(1)}>{t("Next card")}</Button>
        </div>
        <div className="flex flex-wrap gap-2">
          <Button variant="outline" size="sm" disabled={busy} onClick={() => onDecide(card, "dismiss")}>{t("Dismiss")}</Button>
          <Button size="sm" disabled={busy} onClick={() => onDecide(card, "accept")}>{t("Accept")}</Button>
        </div>
      </CardFooter>
    </Card>
  );
}

function Snippet({ label, content }: { label: string; content: string | null }) {
  return <div className="min-w-0 space-y-1.5">
    <h3 className="text-sm font-medium">{label}</h3>
    <pre className="break-words whitespace-pre-wrap rounded-md border bg-muted/40 p-3 text-sm leading-relaxed [overflow-wrap:anywhere]">{content}</pre>
  </div>;
}

function AdviceExample({ card }: { card: RecapCard }) {
  const { t } = useDesktopLocale();
  return <div className="grid gap-3 sm:grid-cols-2">
    <Snippet label={t("Original question")} content={card.before} />
    <Snippet label={t("Suggested question")} content={card.after} />
  </div>;
}

function EvidenceList({ project, card }: { project: string; card: RecapCard }) {
  const { t } = useDesktopLocale();
  if (!card.evidence.length) return null;
  return <div className="space-y-2">
    <h3 className="text-sm font-medium">{t("Supporting traces ({count})", { count: String(card.evidenceCount) })}</h3>
    <ul className="space-y-2 text-sm">
      {card.evidence.map((entry) => (
        <li key={entry.traceId} className="min-w-0 space-y-0.5 break-words">
          <Link className="font-medium underline underline-offset-2" href={`/project/${encodeURIComponent(project)}/traces/${encodeURIComponent(entry.traceId)}`}>
            {t("{source} trace {id}", { source: entry.source || "SDK", id: entry.traceId.slice(0, 8) })}
          </Link>
          {card.kind !== "advice" && <p className="text-muted-foreground">{entry.summary}</p>}
        </li>
      ))}
    </ul>
  </div>;
}

function AssetLink({ asset, project }: { asset: Asset; project: string }) {
  const { t } = useDesktopLocale();
  if (!asset.available) {
    return <p className="text-sm text-muted-foreground">{t(asset.kind === "prompt" ? "Saved Prompt version was deleted." : "Saved Skill version was deleted.")}</p>;
  }
  const projectPart = encodeURIComponent(project);
  const path = asset.kind === "prompt" ? getPromptDetailHref(projectPart, asset.name) : `/project/${projectPart}/skills/${encodeURIComponent(asset.name)}`;
  const query = new URLSearchParams({ version: String(asset.version) });
  if (asset.kind === "prompt") query.set("recapPromptId", asset.id);
  return <Link className="text-sm font-medium underline underline-offset-2" href={`${path}?${query}`}>
    {t(asset.kind === "prompt" ? "Open Prompt" : "Open Skill")}
  </Link>;
}
