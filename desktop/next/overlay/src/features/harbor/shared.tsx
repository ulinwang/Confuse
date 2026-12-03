import { useEffect, useState, type ReactNode } from "react";
import Head from "next/head";
import Link from "next/link";
import { useRouter } from "next/router";
import { Badge } from "@/src/components/design-system/Badge/Badge";
import { EmptyState } from "@/src/components/illustrations/EmptyState/EmptyState";
import Page from "@/src/components/layouts/Page";
import { Button } from "@/src/components/ui/button";
import { Label } from "@/src/components/ui/label";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import { invoke } from "@/src/confuse/native";

export const providers = {
  docker: "Local Docker",
  modal: "Modal",
  daytona: "Daytona",
  e2b: "E2B",
  aliyun: "Alibaba Cloud Agent Sandbox",
  tencent: "Tencent Cloud Agent Sandbox",
  volcengine: "Volcengine AgentKit",
};

export const agents = { oracle: "Oracle", "terminus-2": "Terminus 2", codex: "Codex", "claude-code": "Claude Code" };

export const states = {
  queued: "Queued", running: "Running", canceling: "Canceling", completed: "Completed",
  failed: "Failed", canceled: "Canceled", interrupted: "Interrupted",
};

export type Provider = keyof typeof providers;
export type Agent = keyof typeof agents;
export type Status = keyof typeof states;
export type Profile = {
  provider: Exclude<Provider, "docker">;
  regions: string[];
  fields: string[];
  hasCredentials: boolean;
  profile: { region: string; template: string; generation: string; verifiedAt: string | null } | null;
};
export type Model = { id: string; name: string; model: string; format: string; scope: string; hasKey: boolean };
export type Settings = { profiles: Profile[]; models: Model[]; runtime: boolean; version: string };
export type Doctor = { version: string; docker: "ready" | "missing-cli" | "engine-offline" | "missing-compose" };
export type Source = { id: string; label: string; revision?: string; kind: string; tasks: string[] };
export type SnapshotTask = {
  name: string; fingerprint: string; checksum: string; image?: string; digest?: string; domestic: boolean;
  cpus: number | null; memoryMb: number | null; storageMb: number | null; network: string;
};
export type Preview = Omit<Source, "tasks"> & { tasks: SnapshotTask[]; bindings: Provider[] };
type Usage = { input?: number; output?: number; cache?: number; cost?: number };
export type Trial = {
  id: string; task: string; status: Status; startedAt?: string; finishedAt?: string;
  rewards?: Record<string, number>; steps: { name: string; rewards?: Record<string, number>; error?: string }[];
  error?: string; usage: Usage; agentVersion?: string;
};
export type Run = {
  id: string; name: string; status: Status; agent: Agent; provider: Provider; model?: string;
  source: string; revision?: string; parent?: string; taskCount: number; attempts: number; concurrency: number;
  createdAt: string; updatedAt: string; cleanupPending: boolean; error?: string; canExport?: boolean;
  cleanupScope?: { region: string; template: string; fields: string[]; sandboxIds: string[] };
  outputDiscarded?: boolean;
  trials?: Trial[]; snapshot?: Preview;
  result?: {
    n_total_trials: number; started_at?: string; finished_at?: string;
    stats: { n_completed_trials?: number; n_errored_trials?: number; n_cancelled_trials?: number;
      n_running_trials?: number; n_pending_trials?: number; n_input_tokens?: number;
      n_output_tokens?: number; n_cache_tokens?: number; cost_usd?: number };
  };
};

export const isDomestic = (provider: Provider) => provider === "aliyun" || provider === "tencent" || provider === "volcengine";
export const sharesModelKey = (agent: Agent) => agent === "codex" || agent === "claude-code";
export const isActive = (status: Status) => status === "queued" || status === "running" || status === "canceling";

export function modelCompatible(model: Model, agent: Agent) {
  if (agent === "codex") return model.hasKey && model.format === "openai";
  if (agent === "claude-code") return model.hasKey && model.format === "anthropic";
  return model.format === "openai" || model.format === "anthropic";
}

export function routePart(value: string | string[] | undefined) {
  return typeof value === "string" ? value : "";
}

export function harborRoot(project: string) {
  return `/project/${encodeURIComponent(project)}/harbor`;
}

export function searchState(query: Record<string, string | string[] | undefined>) {
  const params = new URLSearchParams();
  for (const key of ["q", "status", "provider", "page"]) {
    const value = routePart(query[key]).trim();
    if (value) params.set(key, value);
  }
  const encoded = params.toString();
  return encoded ? `?${encoded}` : "";
}

export function useHarborRoute() {
  const router = useRouter();
  const project = routePart(router.query.projectId);
  return { router, project, root: harborRoot(project), back: harborRoot(project) + searchState(router.query) };
}

export function useHarbor<T>(channel: string, parameters: object, enabled: boolean, interval = 0) {
  const payload = JSON.stringify(parameters);
  const identity = channel + payload;
  const [data, setData] = useState<{ identity: string; value?: T; error?: string }>();
  const [version, setVersion] = useState(0);

  useEffect(() => {
    if (!enabled) return;
    let subscribed = true;
    let timer: ReturnType<typeof setTimeout>;
    const refresh = async () => {
      try {
        const value = await invoke<T>(channel, JSON.parse(payload) as object);
        if (subscribed) setData({ identity, value });
      } catch (error) {
        if (subscribed) setData({ identity, error: errorMessage(error) });
      }
      if (subscribed && interval) timer = setTimeout(refresh, interval);
    };
    void refresh();
    return () => { subscribed = false; clearTimeout(timer); };
  }, [channel, enabled, identity, interval, payload, version]);

  const current = data?.identity === identity && enabled ? data : undefined;
  return { value: current?.value, error: current?.error, pending: enabled && !current,
    refresh: () => setVersion(value => value + 1) };
}

export function errorMessage(error: unknown) {
  const text = error instanceof Error ? error.message : String(error);
  return text.split("Error: ").at(-1)?.trim() || text;
}

export function HarborPage({ title, trail, actions, children }: {
  title: string; trail?: { name: string; href?: string }[]; actions?: ReactNode; children: ReactNode;
}) {
  return (
    <Page scrollable headerProps={{ title, breadcrumb: trail, actionButtonsRight: actions }}>
      <Head><title>{`${title} | Confuse`}</title></Head>
      <div className="min-w-0 space-y-4 p-4 sm:p-6">{children}</div>
    </Page>
  );
}

export function HarborError({ error, retry }: { error: string; retry?: () => void }) {
  const { t } = useDesktopLocale();
  return (
    <div role="alert" className="flex flex-wrap items-center gap-2 rounded-md border p-3 text-sm">
      <p className="min-w-0 flex-1 break-words text-destructive">{t(error)}</p>
      {retry && <Button type="button" variant="outline" size="sm" onClick={retry}>{t("Retry")}</Button>}
    </div>
  );
}

export function Loading() {
  const { t } = useDesktopLocale();
  return <p role="status" className="text-muted-foreground text-sm">{t("Loading…")}</p>;
}

export function Missing({ text, href }: { text: string; href: string }) {
  const { t } = useDesktopLocale();
  return (
    <EmptyState size="lg">
      <EmptyState.Title level="h2">{t(text)}</EmptyState.Title>
      <EmptyState.Actions><Button asChild variant="outline"><Link href={href}>{t("Back to Harbor runs")}</Link></Button></EmptyState.Actions>
    </EmptyState>
  );
}

export function RunStatus({ value }: { value: Status }) {
  const { t } = useDesktopLocale();
  return <Badge text={t(states[value])} color={value === "running" ? "filled" : undefined} />;
}

export function Field({ id, label, children }: { id: string; label: string; children: ReactNode }) {
  return <div className="grid min-w-0 gap-1.5"><Label htmlFor={id}>{label}</Label>{children}</div>;
}

export function Picker({ id, label, value, onChange, options, disabled }: {
  id: string; label: string; value: string; onChange: (value: string) => void;
  options: { value: string; label: string; disabled?: boolean }[]; disabled?: boolean;
}) {
  return (
    <Field id={id} label={label}>
      <select id={id} value={value} onChange={event => onChange(event.target.value)} disabled={disabled}
        className="border-input bg-background focus-visible:ring-ring h-9 w-full min-w-0 rounded-md border px-3 text-sm outline-none focus-visible:ring-2 disabled:opacity-50">
        {options.map(option => <option key={option.value} value={option.value} disabled={option.disabled}>{option.label}</option>)}
      </select>
    </Field>
  );
}

export function useRunFormat() {
  const { locale } = useDesktopLocale();
  const number = (value: number | null | undefined) => value == null ? "—" : new Intl.NumberFormat(locale, { maximumFractionDigits: 4 }).format(value);
  const cost = (value: number | null | undefined) => value == null ? "—" : new Intl.NumberFormat(locale, {
    style: "currency", currency: "USD", maximumFractionDigits: 6,
  }).format(value);
  const date = (value?: string) => {
    const timestamp = value ? Date.parse(value) : NaN;
    return Number.isFinite(timestamp)
      ? new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "short" }).format(timestamp)
      : "—";
  };
  const duration = (start?: string, end?: string) => {
    if (!start) return "—";
    const elapsed = (end ? Date.parse(end) : Date.now()) - Date.parse(start);
    if (!Number.isFinite(elapsed)) return "—";
    const seconds = Math.max(0, Math.round(elapsed / 1_000));
    return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60]
      .map(value => String(value).padStart(2, "0")).join(":");
  };
  return { number, cost, date, duration };
}
