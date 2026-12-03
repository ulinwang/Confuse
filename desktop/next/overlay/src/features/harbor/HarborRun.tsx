import { useMemo, useRef, useState, type ReactNode } from "react";
import Link from "next/link";
import { toast } from "sonner";
import { Tabs } from "@/src/components/design-system/Tabs/Tabs";
import { EmptyState } from "@/src/components/illustrations/EmptyState/EmptyState";
import { DataTable } from "@/src/components/table/data-table";
import { type LangfuseColumnDef } from "@/src/components/table/types";
import { Button } from "@/src/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/src/components/ui/card";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "@/src/components/ui/dialog";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import { invoke } from "@/src/confuse/native";
import {
  agents, errorMessage, HarborError, HarborPage, isActive, Loading, Missing, providers, routePart, RunStatus,
  searchState, sharesModelKey, useHarbor, useHarborRoute, useRunFormat, type Run, type Trial,
} from "./shared";

function Facts({ rows }: { rows: [string, ReactNode][] }) {
  return <dl className="grid grid-cols-2 gap-3 text-sm sm:grid-cols-3 xl:grid-cols-4">
    {rows.map(([label, value]) => <div key={label} className="min-w-0">
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="break-words">{value}</dd>
    </div>)}
  </dl>;
}

function rewardText(rewards: Trial["rewards"], number: ReturnType<typeof useRunFormat>["number"]) {
  const entries = Object.entries(rewards ?? {});
  return entries.length ? entries.map(([name, value]) => `${name} ${number(value)}`).join(" · ") : "—";
}

function Artifact({ project, run, trial, kind, active }: {
  project: string; run: string; trial?: string; kind: string; active: boolean;
}) {
  const { t } = useDesktopLocale();
  const artifact = useHarbor<{ text?: string; available: boolean; entries?: { file: string; text: string }[] }>(
    "harbor.artifact", { project, id: run, trial, kind }, true, active ? 2500 : 0,
  );
  if (artifact.error) return <HarborError error={artifact.error} retry={artifact.refresh} />;
  if (artifact.pending) return <Loading />;
  if (!artifact.value?.available) return <p className="text-muted-foreground p-3 text-sm">{t("No output recorded for this view.")}</p>;
  return (
    <div className="space-y-3">
      {(artifact.value.entries ?? [{ file: "", text: artifact.value.text ?? "" }]).map(({ file, text }) => (
        <section className="min-w-0 space-y-2" key={file}>
          {file && <p className="text-muted-foreground break-all font-mono text-xs">{file}</p>}
          <pre tabIndex={0} aria-label={file || t("Run log")}
            className="bg-muted/50 max-h-[32rem] overflow-auto rounded-md border p-3 text-xs leading-relaxed whitespace-pre-wrap break-words">{text}</pre>
        </section>
      ))}
    </div>
  );
}

function RunActions({ run, project, root, refresh }: { run: Run; project: string; root: string; refresh: () => void }) {
  const { t } = useDesktopLocale();
  const { router } = useHarborRoute();
  const [dialog, setDialog] = useState<"cancel" | "rerun">();
  const [busy, setBusy] = useState(false);
  const [share, setShare] = useState(false);
  const [error, setError] = useState("");
  const request = useRef("");

  async function perform(name: "cancel" | "rerun" | "cleanup" | "json" | "csv") {
    setError("");
    setBusy(true);
    try {
      if (name === "rerun") {
        const requestId = request.current || (request.current = crypto.randomUUID());
        const next = await invoke<{ id: string }>("harbor.rerun", { project, id: run.id, requestId, allowModelKey: share });
        setDialog(undefined);
        await router.push(root + "/" + next.id + searchState(router.query));
      } else if (name === "json" || name === "csv") {
        const saved = await invoke<boolean>("desktop.harbor-export", { project, id: run.id, format: name });
        if (saved) toast.success(t("Harbor export saved"));
      } else {
        await invoke(name === "cleanup" ? "harbor.retry-cleanup" : "harbor.cancel", { project, id: run.id });
        refresh();
        setDialog(undefined);
      }
    } catch (cause) {
      const message = errorMessage(cause);
      if (dialog) setError(message);
      else toast.error(t(message));
    } finally { setBusy(false); }
  }

  const live = isActive(run.status);
  return (
    <div className="flex flex-wrap gap-2">
      <Dialog open={Boolean(dialog)} onOpenChange={open => {
        if (!open && !busy) setDialog(undefined);
        if (open) { setDialog(live ? "cancel" : "rerun"); setShare(false); setError(""); }
      }}>
        <DialogTrigger asChild>
          <Button type="button" variant={live ? "outline" : "default"}
            disabled={run.status === "canceling" || busy || (!live && !run.snapshot)}>
            {t(live ? "Cancel run" : "Rerun snapshot")}
          </Button>
        </DialogTrigger>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t(dialog === "cancel" ? "Cancel run" : "Rerun snapshot")}</DialogTitle>
            <DialogDescription>{t(dialog === "cancel" ?
              "Stop queued trials and release the run’s sandboxes. Completed results will remain available." :
              "Create a new run from the saved tasks and configuration.")}</DialogDescription>
          </DialogHeader>
          {dialog === "rerun" && sharesModelKey(run.agent) && <label className="flex items-start gap-2 text-sm">
            <input type="checkbox" checked={share} className="accent-primary mt-1" onChange={event => setShare(event.target.checked)} />
            <span>{t("Allow {agent} to use this model API key inside the sandbox for this run.", { agent: t(agents[run.agent]) })}</span>
          </label>}
          {error && <HarborError error={error} />}
          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={() => setDialog(undefined)}>{t("Back")}</Button>
            <Button type="button" variant={dialog === "cancel" ? "destructive" : "default"}
              disabled={Boolean(busy || (dialog === "rerun" && sharesModelKey(run.agent) && !share))}
              onClick={() => { if (dialog) void perform(dialog); }}>{t(dialog === "cancel" ? "Cancel run" : "Rerun snapshot")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      {!live && run.cleanupPending &&
        <Button type="button" variant="outline" onClick={() => void perform("cleanup")} disabled={busy}>{t("Retry sandbox cleanup")}</Button>}
      {run.canExport && <>
        <Button type="button" variant="outline" onClick={() => void perform("json")} disabled={busy}>{t("Export JSON")}</Button>
        <Button type="button" variant="outline" onClick={() => void perform("csv")} disabled={busy}>{t("Export trial CSV")}</Button>
      </>}
    </div>
  );
}

function Snapshot({ run }: { run: Run }) {
  const { t } = useDesktopLocale();
  return (
    <Card>
      <CardHeader><CardTitle className="text-base">{t("Task snapshot")}</CardTitle></CardHeader>
      <CardContent>
        <ul className="space-y-3 text-sm">
          {run.snapshot?.tasks.map((task) => <li key={task.name} className="space-y-1 border-b pb-2 last:border-0">
            <p className="break-all font-medium">{task.name}</p>
            <p className="text-muted-foreground break-all">{t("Task checksum")} <code>{task.checksum}</code></p>
            <p className="text-muted-foreground break-all">{t("Environment fingerprint")} <code>{task.fingerprint}</code></p>
            {task.image && <p className="text-muted-foreground break-all">{t("Image")} <code>{task.image}</code></p>}
          </li>)}
        </ul>
      </CardContent>
    </Card>
  );
}

function TrialTable({ run, root }: { run: Run; root: string }) {
  const { t } = useDesktopLocale();
  const { router } = useHarborRoute();
  const { duration, number, cost } = useRunFormat();
  const suffix = searchState(router.query);
  const columns = useMemo<LangfuseColumnDef<Trial>[]>(() => [
    { accessorKey: "task", header: t("Task"), isFlexWidth: true, cell: ({ row }) =>
      <Link href={root + "/" + run.id + "/trials/" + encodeURIComponent(row.original.id) + suffix}
        className="block truncate font-medium underline-offset-4 hover:underline">
        {row.original.task}<span className="ml-1 text-muted-foreground text-xs">{row.original.id.split("__").at(-1)}</span>
      </Link> },
    { accessorKey: "status", header: t("Status"), size: 100, cell: ({ row }) =>
      <RunStatus value={row.original.status === "running" && !isActive(run.status) ? run.status : row.original.status} /> },
    { accessorKey: "rewards", header: t("Rewards"), size: 160, cell: ({ row }) => rewardText(row.original.rewards, number) },
    { id: "duration", accessorKey: "startedAt", header: t("Duration"), size: 100, cell: ({ row }) =>
      duration(row.original.startedAt, row.original.finishedAt ?? (!isActive(run.status) ? run.updatedAt : undefined)) },
    { id: "cost", accessorKey: "usage.cost", header: t("Recorded cost"), size: 115, cell: ({ row }) => cost(row.original.usage.cost) },
  ], [cost, duration, number, root, run.id, run.status, run.updatedAt, suffix, t]);
  if (!run.trials?.length) return (
    <EmptyState size="sm"><EmptyState.Title level="h2">{t("No trials recorded yet")}</EmptyState.Title></EmptyState>
  );
  return <DataTable columns={columns} tableName="confuse-harbor-trials" hidePagination data={{ isLoading: false, isError: false, data: run.trials }} />;
}

export function HarborRun() {
  const { t } = useDesktopLocale();
  const { router, project, root, back } = useHarborRoute();
  const id = routePart(router.query.runId);
  const result = useHarbor<Run>("harbor.detail", { project, id }, Boolean(project && id), 2100);
  if (!result.value) return (
    <HarborPage title="Harbor">{result.error ? <Missing text={result.error} href={back} /> : <Loading />}</HarborPage>
  );
  const run = result.value;
  return <RunBody key={run.id} project={project} root={root} back={back} run={run} refresh={result.refresh} title={run.name || t("Harbor run")} />;
}

function RunBody({ project, root, back, run, refresh, title }: {
  project: string; root: string; back: string; run: Run; refresh: () => void; title: string;
}) {
  const { t } = useDesktopLocale();
  const { date, number, cost, duration } = useRunFormat();
  const stats = run.result?.stats;
  const done = stats?.n_completed_trials ?? 0;
  const total = run.result?.n_total_trials ?? run.taskCount * run.attempts;
  const scores = new Map<string, { total: number; count: number }>();
  for (const trial of run.trials ?? []) {
    for (const [metric, value] of Object.entries(trial.rewards ?? {})) {
      if (typeof value !== "number") continue;
      const score = scores.get(metric) ?? { total: 0, count: 0 };
      scores.set(metric, { total: score.total + value, count: score.count + 1 });
    }
  }
  const summary = [...scores].map(([metric, score]) => `${metric} ${number(score.total / score.count)}`).join(" · ") || "—";
  return (
    <HarborPage title={title} trail={[{ name: "Harbor", href: back }, { name: title }]}
      actions={<RunActions key={run.id} run={run} project={project} root={root} refresh={refresh} />}>
      <Card>
        <CardHeader>
          <div className="flex flex-wrap items-center gap-3">
            <RunStatus value={run.status} />
            <p role="status" className="text-sm">{t("{done} of {total} trials completed", { done: number(done), total: number(total) })}</p>
          </div>
          <progress className="accent-primary h-2 w-full" aria-label={t("Trial progress")} value={done} max={total} />
        </CardHeader>
        <CardContent>
          <Facts rows={[
            [t("Task source"), run.source], [t("Registry revision"), run.revision ?? "—"],
            [t("Environment"), t(providers[run.provider])], [t("Agent"), t(agents[run.agent])],
            [t("Model"), run.model ?? "—"], [t("Created at"), date(run.createdAt)],
            [t("Duration"), duration(run.result?.started_at, run.result?.finished_at ?? (!isActive(run.status) ? run.updatedAt : undefined))],
            [t("Mean rewards"), summary], [t("Input tokens"), number(stats?.n_input_tokens)],
            [t("Output tokens"), number(stats?.n_output_tokens)], [t("Cache tokens"), number(stats?.n_cache_tokens)],
            [t("Recorded cost"), cost(stats?.cost_usd)], [t("Failed trials"), number(stats?.n_errored_trials)],
            [t("Canceled trials"), number(stats?.n_cancelled_trials)],
            ...(run.parent ? [[t("Rerun of"), <Link className="underline" href={root + "/" + run.parent}>{run.parent}</Link>] as [string, ReactNode]] : []),
          ]} />
        </CardContent>
      </Card>
      {run.error && <HarborError error={run.error} />}
      {run.outputDiscarded && <HarborError error="Confuse discarded raw output because the run’s original credentials could no longer be verified." />}
      {!isActive(run.status) && run.cleanupPending && <HarborError error="Sandbox cleanup is pending. Retry when the provider or Docker engine is available." />}
      <Tabs defaultValue="trials">
        <Tabs.List aria-label={t("Run results")} variant="underline">
          <Tabs.Trigger value="trials">{t("Trials")}</Tabs.Trigger>
          <Tabs.Trigger value="log">{t("Run log")}</Tabs.Trigger>
          <Tabs.Trigger value="snapshot">{t("Task snapshot")}</Tabs.Trigger>
        </Tabs.List>
        <Tabs.Content value="trials"><div className="pt-3"><TrialTable run={run} root={root} /></div></Tabs.Content>
        <Tabs.Content value="log"><div className="pt-3"><Artifact project={project} run={run.id} kind="run" active={isActive(run.status)} /></div></Tabs.Content>
        <Tabs.Content value="snapshot"><div className="pt-3"><Snapshot run={run} /></div></Tabs.Content>
      </Tabs>
    </HarborPage>
  );
}

const artifacts = { trial: "Trial log", agent: "Agent log", verifier: "Verifier log", atif: "ATIF trajectory" };

export function HarborTrial() {
  const { t } = useDesktopLocale();
  const { date, number, cost, duration } = useRunFormat();
  const { router, project, root, back } = useHarborRoute();
  const id = routePart(router.query.runId);
  const trialId = routePart(router.query.trialId);
  const result = useHarbor<Run>("harbor.detail", { project, id }, Boolean(project && id && trialId), 2100);
  if (!result.value) return (
    <HarborPage title="Harbor">{result.error ? <Missing text={result.error} href={back} /> : <Loading />}</HarborPage>
  );
  const run = result.value;
  const runHref = root + "/" + id + searchState(router.query);
  const trial = run.trials?.find(value => value.id === trialId);
  if (!trial) return <HarborPage title={t("Trial not found")}>
    <Missing text="Trial not found" href={back} /><Button asChild variant="outline"><Link href={runHref}>{t("Back to run")}</Link></Button>
  </HarborPage>;
  const active = isActive(run.status);
  return (
    <HarborPage title={trial.task} trail={[{ name: "Harbor", href: back }, { name: run.name, href: runHref }, { name: trial.task }]}>
      <Card>
        <CardHeader><div className="flex flex-wrap items-center gap-2">
          <RunStatus value={trial.status === "running" && !active ? run.status : trial.status} />
          <code className="text-muted-foreground break-all text-xs">{trial.id}</code></div></CardHeader>
        <CardContent><Facts rows={[
          [t("Started at"), date(trial.startedAt)], [t("Finished at"), date(trial.finishedAt)],
          [t("Agent version"), trial.agentVersion ?? "—"],
          [t("Duration"), duration(trial.startedAt, trial.finishedAt ?? (!active ? run.updatedAt : undefined))],
          [t("Rewards"), rewardText(trial.rewards, number)], [t("Input tokens"), number(trial.usage.input)],
          [t("Output tokens"), number(trial.usage.output)], [t("Cache tokens"), number(trial.usage.cache)],
          [t("Recorded cost"), cost(trial.usage.cost)],
        ]} /></CardContent>
      </Card>
      {trial.error && <HarborError error={trial.error} />}
      {trial.steps.length > 0 && <Card><CardHeader><CardTitle className="text-base">{t("Task steps")}</CardTitle></CardHeader>
        <CardContent><ul className="space-y-2 text-sm">{trial.steps.map(step => <li key={step.name}>
          <span className="font-medium">{step.name}</span> · {rewardText(step.rewards, number)} {step.error}
        </li>)}</ul></CardContent></Card>}
      <Tabs defaultValue="trial" key={trialId}>
        <Tabs.List aria-label={t("Trial artifacts")} variant="underline">
          {Object.entries(artifacts).map(([kind, label]) => <Tabs.Trigger key={kind} value={kind}>{t(label)}</Tabs.Trigger>)}
        </Tabs.List>
        {Object.keys(artifacts).map(kind => <Tabs.Content key={kind} value={kind}>
          <div className="pt-3"><Artifact project={project} run={id} trial={trialId} kind={kind} active={active} /></div>
        </Tabs.Content>)}
      </Tabs>
    </HarborPage>
  );
}
