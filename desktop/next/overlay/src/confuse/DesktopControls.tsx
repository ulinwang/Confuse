import { Root as DialogState } from "@radix-ui/react-dialog";
import { RefreshCw } from "@langfuse/icons";
import { useQuery } from "@tanstack/react-query";
import Link from "next/link";
import { useRouter } from "next/router";
import { createContext, type ReactNode, useCallback, useContext, useEffect, useRef, useState } from "react";
import { Button } from "@/src/components/ui/button";
import { Dialog } from "@/src/components/design-system/Dialog/Dialog";
import { useDesktopLocale } from "./DesktopLocale";
import { type DesktopState, invoke } from "./native";

const agents = {
  "kimi-code": "Kimi Code",
  codex: "Codex",
  "claude-code": "Claude Code",
  "deepseek-harness": "DeepSeek Harness",
  pi: "Pi",
  antigravity: "Antigravity",
  "antigravity-ide": "Antigravity IDE",
} as const;
type Agent = keyof typeof agents;
type Selection = { agent: Agent; root: string; history: boolean };
type Installation = {
  agent: Agent; executable: string | null; root: string; rootReadable: boolean;
};
const importErrors = {
  "permission-denied": "Permission denied",
  "directory-unavailable": "Session directory unavailable",
  "connection-failed": "Connection failed",
} as const;
type Source = {
  selection: Selection;
  pending: boolean;
  active: boolean;
  importError: keyof typeof importErrors | null;
  preparation: { filesScanned: number; filesTotal: number | null } | null;
};
type Notice = {
  id: string | number; title: string; message: string; source: string | null;
  level: string; createdAt: string; read: boolean;
};
type AccountPanel = "setup" | "notifications";
type Panel = AccountPanel | "uninstall";

const DesktopControlsContext = createContext<{
  unread: number;
  requestAccountPanel: (panel: AccountPanel) => void;
  onAccountMenuClosed: (event: Event) => boolean;
}>({ unread: 0, requestAccountPanel: () => {}, onAccountMenuClosed: () => false });

export function useDesktopControls() {
  return useContext(DesktopControlsContext);
}

export function useAccountMenuLabel(name: string) {
  const { t } = useDesktopLocale();
  const { unread } = useDesktopControls();
  const account = t("Account menu for {name}", { name });
  return unread ? t("{account}, {count} unread notifications", { account, count: unread }) : account;
}

export function AccountUnreadDot({ className }: { className: string }) {
  const { unread } = useDesktopControls();
  return unread > 0 ? (
    <span data-desktop-unread aria-hidden="true" className={`bg-primary-accent ring-background absolute size-2 rounded-full ring-2 ${className}`} />
  ) : null;
}

export function DesktopControlsProvider({ children }: { children: ReactNode }) {
  const router = useRouter();
  const routeProject = typeof router.query.projectId === "string" ? router.query.projectId : null;
  const [lastProject, setLastProject] = useState("local");
  const project = routeProject ?? lastProject;
  const { locale, t } = useDesktopLocale();
  const [panel, setPanel] = useState<Panel | null>(null);
  const currentPanel = useRef<Panel | null>(null);
  const requestedAccountPanel = useRef<AccountPanel | null>(null);
  const restoreAccountFocus = useRef(false);
  const [firstLaunch, setFirstLaunch] = useState(false);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const noticesQuery = useQuery({
    queryKey: ["desktop-notifications", project],
    queryFn: () => invoke<Notice[]>("notifications.list", { project }),
    enabled: typeof window !== "undefined" && Boolean(window.confuse),
    refetchInterval: 3_000,
    refetchIntervalInBackground: true,
  });
  const notices = noticesQuery.data ?? [];
  const unread = notices.filter(notice => !notice.read).length;

  useEffect(() => { if (routeProject) setLastProject(routeProject); }, [routeProject]);

  const showPanel = useCallback((next: Panel | null) => {
    currentPanel.current = next;
    setError("");
    setPanel(next);
  }, []);

  function onAccountMenuClosed(event: Event) {
    const next = requestedAccountPanel.current;
    if (next === null) return false;
    requestedAccountPanel.current = null;
    restoreAccountFocus.current = true;
    event.preventDefault();
    showPanel(next);
    return true;
  }

  function onDesktopDialogClosed(event: Event) {
    if (!restoreAccountFocus.current) return;
    event.preventDefault();
    if (!currentPanel.current) {
      restoreAccountFocus.current = false;
      document.querySelector<HTMLButtonElement>("[data-confuse-account-menu]")?.focus({ preventScroll: true });
    }
  }

  useEffect(() => {
    if (!window.confuse) return;
    let active = true;
    invoke<DesktopState>("desktop.get-state").then(state => {
      if (active && !state.onboarded) {
        setFirstLaunch(true);
        showPanel("setup");
      }
    }).catch(error => { if (active) setError(error.message); });
    const closeSetup = window.confuse.onReopenSetup(() => showPanel("setup"));
    const closeUninstall = window.confuse.onUninstallRequested(() => showPanel("uninstall"));
    return () => { active = false; closeSetup(); closeUninstall(); };
  }, [showPanel]);

  async function drive(action: () => Promise<unknown>) {
    setBusy(true);
    setError("");
    try {
      await action();
    } catch (error) {
      setError((error as Error).message);
    } finally {
      setBusy(false);
    }
  }

  const close = () => { if (!busy) showPanel(null); };
  const noticeError = error || noticesQuery.error?.message;
  return (
    <DesktopControlsContext.Provider value={{
      unread,
      requestAccountPanel: (panel) => { requestedAccountPanel.current = panel; },
      onAccountMenuClosed,
    }}>
      {children}
      {panel === "setup" && (
        <ConnectAgents key={project} project={project} firstLaunch={firstLaunch} onCloseAutoFocus={onDesktopDialogClosed} onClose={() => {
          setFirstLaunch(false); close();
        }} />
      )}
      {panel === "notifications" && (
        <DialogState open onOpenChange={open => { if (!open) close(); }}>
          <Dialog title={t("Notifications")} closeLabel={t("Close")} onCloseAutoFocus={onDesktopDialogClosed}>
            <Dialog.Body>
              {noticeError && <p role="alert" className="text-destructive">{noticeError}</p>}
              {unread > 0 && <Button className="self-start" variant="secondary" disabled={busy} onClick={() => void drive(async () => {
                await invoke("notifications.mark-read", { project });
                await noticesQuery.refetch({ throwOnError: true });
              })}>{t("Mark all read")}</Button>}
              {notices.length === 0 && !noticeError && <p className="text-muted-foreground">{t(noticesQuery.isPending ? "Loading…" : "No notifications")}</p>}
              <ul className="flex flex-col gap-4">
                {notices.map(notice => (
                  <li key={notice.id} className="flex flex-col gap-1">
                    <div className="flex items-baseline justify-between gap-4">
                      <strong className={notice.read ? "font-medium" : "font-bold"}>{!notice.source || notice.source === "recap" ? t(notice.title) : notice.title}</strong>
                      <time dateTime={notice.createdAt} className="shrink-0 text-xs text-muted-foreground">
                        {new Date(notice.createdAt).toLocaleString(locale)}
                      </time>
                    </div>
                    <p className="break-words text-muted-foreground">{noticeText(notice, t)}</p>
                    {notice.source === "recap" && (
                      <Link className="self-start text-sm font-medium underline underline-offset-2"
                        href={`/project/${encodeURIComponent(project)}/recap`} onClick={close}>{t("Open Recap")}</Link>
                    )}
                    {notice.source && Object.hasOwn(agents, notice.source) && notice.level !== "success" && (
                      <Button variant="secondary" className="self-start" disabled={busy} onClick={() => void drive(async () => {
                        await invoke("agents.retry", { project, agent: notice.source });
                        await noticesQuery.refetch({ throwOnError: true });
                      })}>{t("Retry")}</Button>
                    )}
                  </li>
                ))}
              </ul>
            </Dialog.Body>
          </Dialog>
        </DialogState>
      )}
      {panel === "uninstall" && (
        <DialogState open onOpenChange={open => { if (!open) close(); }}>
          <Dialog title={t("Uninstall Confuse")} closeLabel={t("Cancel")} onCloseAutoFocus={onDesktopDialogClosed} actions={[{
            label: t("Uninstall"), variant: "destructive", disabled: busy, loading: busy,
            onClick: () => void drive(() => invoke("desktop.uninstall", { confirmed: true })),
          }]}>
            <Dialog.Body>
              <p>{t("Move Confuse to Trash and delete its local workspace and credentials?")}</p>
              {error && <p role="alert" className="text-destructive">{error}</p>}
            </Dialog.Body>
          </Dialog>
        </DialogState>
      )}
    </DesktopControlsContext.Provider>
  );
}

function noticeText(notice: Notice, t: ReturnType<typeof useDesktopLocale>["t"]) {
  if (notice.source === "recap") return t(notice.message);
  if (!notice.source || !Object.hasOwn(agents, notice.source)) return notice.message;
  const imported = /^Connected · (\d+) files · (\d+) records imported$/.exec(notice.message);
  if (imported) return t("Connected · {files} files · {records} records imported", { files: imported[1], records: imported[2] });
  const skipped = /^Connected · (\d+) records imported · (\d+) skipped$/.exec(notice.message);
  if (skipped) return t("Connected · {records} records imported · {skipped} skipped", { records: skipped[1], skipped: skipped[2] });
  return t(notice.message);
}

function ConnectAgents({ project, firstLaunch, onClose, onCloseAutoFocus }: {
  project: string; firstLaunch: boolean; onClose: () => void; onCloseAutoFocus: (event: Event) => void;
}) {
  const { t } = useDesktopLocale();
  const [installations, setInstallations] = useState<Installation[]>([]);
  const [selected, setSelected] = useState<Partial<Record<Agent, Selection>>>({});
  const [busy, setBusy] = useState(false);
  const [submitted, setSubmitted] = useState(false);
  const [scanning, setScanning] = useState(true);
  const [error, setError] = useState("");
  const sourcesQuery = useQuery({
    queryKey: ["desktop-agent-sources", project],
    queryFn: () => invoke<Source[]>("agents.status", { project }),
    refetchInterval: 1_000,
    refetchIntervalInBackground: true,
  });
  const statusError = error || sourcesQuery.error?.message;

  const scan = useCallback(async () => {
    setScanning(true);
    setError("");
    try {
      const data = await invoke<{ installations: Installation[] }>("agents.scan", { project });
      setInstallations(data.installations);
    } catch (error) {
      setError((error as Error).message);
    } finally { setScanning(false); }
  }, [project]);

  useEffect(() => { void scan(); }, [scan]);
  async function submit(selections: Selection[]) {
    setBusy(true);
    setError("");
    try {
      const receipt = await invoke<{ state: "queued" | "complete" }>(
        firstLaunch ? "desktop.complete-onboarding" : "agents.connect", { project, selections },
      );
      if (receipt.state === "complete") {
        onClose();
      } else {
        setSubmitted(true);
        void sourcesQuery.refetch();
      }
    } catch (error) {
      setError((error as Error).message);
    } finally { setBusy(false); }
  }

  function select(agent: Agent, root: string) {
    setSelected(previous => ({ ...previous, [agent]: { agent, root, history: previous[agent]?.history ?? false } }));
  }

  const choices = Object.values(selected);
  const canClose = !busy && (!firstLaunch || submitted);
  return (
    <DialogState open onOpenChange={open => { if (!open && canClose) onClose(); }}>
      <Dialog title={t("Connect Agents")} closeLabel={t(submitted ? "Close" : "Cancel")} onCloseAutoFocus={onCloseAutoFocus} size="md" requireExplicitClose={!canClose} hideCloseButton={firstLaunch && !submitted}
        actions={submitted ? [
          { label: t("Close"), onClick: onClose },
        ] : [
          ...(firstLaunch ? [{ label: t("Skip"), variant: "secondary" as const, disabled: busy, onClick: () => void submit([]) }] : []),
          { label: t("Connect"), disabled: busy || scanning || choices.length === 0, loading: busy, onClick: () => void submit(choices) },
        ]}
      >
        <Dialog.Body>
          {statusError && <p role="alert" className="text-destructive">{statusError}</p>}
          <Button variant="secondary" className="self-end" disabled={scanning || busy} onClick={() => void scan()}>
            <RefreshCw size="base" /> {t(scanning ? "Scanning…" : "Rescan")}
          </Button>
          {Object.entries(agents).map(([key, name]) => {
            const agent = key as Agent;
            const installation = installations.find(item => item.agent === agent);
            const source = sourcesQuery.data?.find(item =>
              item.selection.agent === agent && (item.active || item.preparation || item.importError === "connection-failed"));
            const choice = selected[agent];
            const canSelect = Boolean(choice || installation?.rootReadable);
            const importError = source?.pending ? null : source?.importError;
            const status = connectionStatus(source, installation, t);
            return (
              <div key={agent} className="flex flex-wrap items-start justify-between gap-3">
                <div className="flex min-w-0 flex-1 flex-col gap-2">
                  <label className="flex items-center gap-2">
                    <input type="checkbox" disabled={submitted || busy || scanning || !canSelect} checked={!!choice} onChange={event => {
                      if (event.target.checked && installation) select(agent, installation.root);
                      else setSelected(previous => { const next = { ...previous }; delete next[agent]; return next; });
                    }} />
                    <span className="font-medium">{name}</span>
                    <span aria-live="polite" className={importError ? "text-xs text-destructive" : "text-xs text-muted-foreground"}>{status}</span>
                  </label>
                  {(choice?.root || source?.selection.root) && (
                    <span className="truncate text-xs text-muted-foreground" title={choice?.root ?? source?.selection.root}>
                      {choice?.root ?? source?.selection.root}
                    </span>
                  )}
                  {choice && (
                    <label className="flex items-center gap-2">
                      <input type="checkbox" disabled={busy || submitted} checked={choice.history} onChange={event => {
                        setSelected(previous => ({ ...previous, [agent]: { ...choice, history: event.target.checked } }));
                      }} /> {t("Import history")}
                    </label>
                  )}
                </div>
                <Button variant="secondary" disabled={submitted || busy || scanning} onClick={async () => {
                  try {
                    const root = await invoke<string | null>("desktop.pick-directory");
                    if (root) select(agent, root);
                  } catch (error) { setError((error as Error).message); }
                }}>{t("Choose folder")}</Button>
                {(source?.active || source?.preparation) && <Button variant="ghost" disabled={busy} onClick={async () => {
                  try { await invoke("agents.disable", { project, agent }); await sourcesQuery.refetch({ throwOnError: true }); }
                  catch (error) { setError((error as Error).message); }
                }}>{t(source.preparation ? "Cancel connection" : "Disconnect")}</Button>}
              </div>
            );
          })}
        </Dialog.Body>
      </Dialog>
    </DialogState>
  );
}

function connectionStatus(source: Source | undefined, installation: Installation | undefined, t: ReturnType<typeof useDesktopLocale>["t"]) {
  const progress = source?.preparation;
  if (progress) {
    return progress.filesTotal === null
      ? t("Preparing connection…")
      : t("Preparing connection · {scanned}/{total} files", { scanned: progress.filesScanned, total: progress.filesTotal });
  }
  if (source?.pending) return t("Importing…");
  if (source?.importError) return t(importErrors[source.importError]);
  if (source) return t("Connected");
  if (installation?.rootReadable) return t("Detected");
  return t(installation?.executable ? "Choose session folder" : "Undetected");
}

export function LocalExport({ project }: { project: string }) {
  const { t } = useDesktopLocale();
  const [format, setFormat] = useState("jsonl");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ path: string; count: number }>();
  const [error, setError] = useState("");
  return (
    <section className="flex flex-col gap-3">
      <h2 className="font-bold">{t("Local export")}</h2>
      <div className="flex items-center gap-3">
        <select aria-label={t("Export format")} value={format} onChange={event => setFormat(event.target.value)}>
          <option value="jsonl">JSONL</option>
          <option value="csv">CSV</option>
        </select>
        <Button variant="secondary" disabled={busy} onClick={async () => {
          setBusy(true); setError("");
          try {
            const directory = await invoke<string | null>("desktop.pick-directory");
            if (directory) setResult(await invoke("workspace.export", { project, data: { directory, format } }));
          } catch (error) { setError((error as Error).message); }
          finally { setBusy(false); }
        }}>{t("Export traces")}</Button>
      </div>
      {error && <p role="alert" className="text-destructive">{error}</p>}
      {result && <p role="status" className="break-all">{t("{count} traces saved to {path}", result)}</p>}
    </section>
  );
}
