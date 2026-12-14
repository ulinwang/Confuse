import { Root as DialogState } from "@radix-ui/react-dialog";
import { FolderOpen, FolderSearch, Plus, RefreshCw } from "@langfuse/icons";
import { useQuery } from "@tanstack/react-query";
import { type ComponentProps, useCallback, useEffect, useState } from "react";
import { Badge } from "@/src/components/design-system/Badge/Badge";
import { Button } from "@/src/components/ui/button";
import { Checkbox } from "@/src/components/design-system/Checkbox/Checkbox";
import { Dialog } from "@/src/components/design-system/Dialog/Dialog";
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuTrigger,
} from "@/src/components/ui/dropdown-menu";
import { IconButton } from "@/src/components/design-system/IconButton/IconButton";
import { Progress } from "@/src/components/design-system/Progress/Progress";
import { Spinner } from "@/src/components/design-system/Spinner/Spinner";
import { FormError } from "@/src/components/design-system/FormError/FormError";
import { Switch } from "@/src/components/design-system/Switch/Switch";
import { Tooltip } from "@/src/components/design-system/Tooltip/Tooltip";
import {
  agents, agentSetup, connectionView, importErrors, reconcileFolders,
  type Agent, type Drafts, type Installation, type Selection, type Source,
} from "./agentSetup";
import { useDesktopLocale } from "./DesktopLocale";
import { invoke } from "./native";

export function ConnectAgents({ project, firstLaunch, onClose, onCloseAutoFocus }: {
  project: string; firstLaunch: boolean; onClose: () => void; onCloseAutoFocus: (event: Event) => void;
}) {
  const { t } = useDesktopLocale();
  const [installations, setInstallations] = useState<Installation[]>([]);
  const [drafts, setDrafts] = useState<Drafts>({});
  const [busy, setBusy] = useState(false);
  const [view, setView] = useState(() => connectionView(project));
  const [scanning, setScanning] = useState(true);
  const [error, setError] = useState("");
  const sourcesQuery = useQuery({
    queryKey: view.queryKey,
    queryFn: () => invoke<Source[]>("agents.status", { project }),
    gcTime: 0,
    retry: false, // The polling interval also retries failed status reads.
    meta: { silentAllErrors: true }, // Status failures are shown inline.
    refetchInterval: 1_000,
    refetchIntervalInBackground: true,
  });
  const { available, connections, missing, selections, waitingForStatus } =
    agentSetup(installations, sourcesQuery.data, drafts, view);
  const statusError = error || (sourcesQuery.error
    ? t("Connection status is unavailable. Retrying automatically.")
    : "");
  const showingProgress = view.page === "progress";
  const canClose = !busy && (!firstLaunch || showingProgress);
  const disabled = busy || scanning || waitingForStatus;

  const scan = useCallback(async () => {
    setScanning(true);
    setError("");
    try {
      const data = await invoke<{ installations: Installation[] }>("agents.scan", { project });
      setInstallations(data.installations);
      setDrafts(previous => reconcileFolders(previous, data.installations));
    } catch (error) {
      setError((error as Error).message);
    } finally { setScanning(false); }
  }, [project]);

  useEffect(() => { void scan(); }, [scan]);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError("");
    try { await action(); }
    catch (error) { setError((error as Error).message); }
    finally { setBusy(false); }
  }

  function submit(choices: Selection[]) {
    void run(async () => {
      const receipt = await invoke<{ state: "queued" | "complete" }>(
        firstLaunch ? "desktop.complete-onboarding" : "agents.connect", { project, selections: choices },
      );
      if (receipt.state === "complete") return onClose();
      setView(connectionView(project, "progress", choices));
    });
  }

  function pickFolder(agent: Agent) {
    void run(async () => {
      const root = await invoke<string | null>("desktop.pick-directory");
      if (!root) return;
      setDrafts(previous => {
        const old = previous[agent];
        const history = old?.root === root && old.history;
        return { ...previous, [agent]: { root, selected: true, history, custom: true } };
      });
    });
  }

  function folderButton(agent: Agent) {
    const label = t("Choose session folder for {agent}", { agent: agents[agent] });
    return (
      <Tooltip label={label}>
        {({ getTriggerProps }) => (
          <IconButton label={label} icon={FolderOpen} disabled={disabled}
            {...getTriggerProps({ onClick: () => pickFolder(agent) })} />
        )}
      </Tooltip>
    );
  }

  const empty = !connections.length && !available.length;
  const canSelect = available.length > 0;
  const actions: NonNullable<ComponentProps<typeof Dialog>["actions"]>[number][] = [];
  if (firstLaunch && !showingProgress) {
    actions.push({
      label: t("Skip for now"), variant: canSelect ? "secondary" : "default",
      disabled: busy, onClick: () => submit([]),
    });
  }
  if (canSelect) {
    actions.push({
      label: t(selections.some(item => item.history) ? "Connect and import" : "Connect"),
      disabled: disabled || !selections.length, onClick: () => submit(selections),
    });
  }
  const addManually = missing.length > 0 && (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button variant="outline" disabled={disabled} className="gap-1.5">
          <Plus size="base" aria-hidden />{t("Add agent manually")}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align={empty ? "center" : "start"} maxHeight="min(20rem, var(--radix-dropdown-menu-content-available-height))">
        <DropdownMenuLabel>{t("Choose an agent to locate its session folder")}</DropdownMenuLabel>
        {missing.map(({ agent, installed }) => (
          <DropdownMenuItem key={agent} onSelect={() => pickFolder(agent)} className="gap-2">
            <FolderOpen color="muted" aria-hidden />
            <span className="mr-auto">{agents[agent]}</span>
            <Badge size="sm" text={t(installed ? "Choose session folder" : "Undetected")} />
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  );

  return (
    <DialogState open onOpenChange={open => { if (!open && canClose) onClose(); }}>
      <Dialog size="md" noCapture title={t(showingProgress ? "Connection status" : "Connect local agents")}
        closeLabel={t(showingProgress || !canSelect ? "Close" : "Cancel")} onCloseAutoFocus={onCloseAutoFocus}
        requireExplicitClose={!canClose} hideCloseButton={firstLaunch && !showingProgress}
        actions={actions}>
        <Dialog.Body separators="both">
          {showingProgress ? (
            <p className="text-muted-foreground">{t("You can close this window. Imports continue in the background and results appear in Notifications.")}</p>
          ) : (
            <div className="flex items-center justify-between gap-4">
              <p className="text-muted-foreground">{t(empty && !scanning && !waitingForStatus
                ? "Choose an agent and locate its session folder, or scan again."
                : "Select agents to sync new sessions. You can also import past sessions.")}</p>
              <Button className="shrink-0 gap-1.5" variant="ghost" disabled={disabled} onClick={() => void scan()}>
                {scanning ? <Spinner size="sm" /> : <RefreshCw size="base" aria-hidden />}
                {t(scanning ? "Scanning…" : "Rescan")}
              </Button>
            </div>
          )}
          <FormError message={statusError} announce />
          {connections.length > 0 && (
            <ul className="divide-y rounded-md border">
              {connections.map(({ agent, root, source }) => {
                const active = source?.active || source?.preparation;
                const action = source?.preparation ? "Cancel connection" : active ? "Disconnect" : "Retry";
                return (
                  <li key={agent} className="flex items-center gap-3 px-3 py-2">
                    <div className="flex min-w-0 flex-1 flex-col gap-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-medium">{agents[agent]}</span>
                        {waitingForStatus
                          ? <Badge role="status" text={t("Waiting for connection status…")} color="info" />
                          : <ConnectionStatus source={source} />}
                      </div>
                      <span title={root} className="truncate text-xs text-muted-foreground">{root}</span>
                      {source?.preparation?.filesTotal ? (
                        <Progress value={Math.min(100, 100 * source.preparation.filesScanned / source.preparation.filesTotal)} />
                      ) : null}
                    </div>
                    {!showingProgress && !waitingForStatus && folderButton(agent)}
                    {(active || source?.importError === "connection-failed") && (
                      <Button variant="ghost" disabled={busy} onClick={() => void run(async () => {
                        await invoke(active ? "agents.disable" : "agents.retry", { project, agent });
                        setView(connectionView(project, view.page, connections));
                      })}>{t(action)}</Button>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
          {!showingProgress && (empty ? (
            <div className="flex flex-col items-center gap-3 rounded-md border border-dashed py-8">
              {scanning ? <Spinner size="lg" variant="muted" /> : waitingForStatus ? (
                <span role="status">{t("Waiting for connection status…")}</span>
              ) : <>
                <FolderSearch size="xl" color="muted" aria-hidden />
                <span className="font-medium">{t("No session folders found")}</span>
                {addManually}
              </>}
            </div>
          ) : <>
            {canSelect && (
              <div className="rounded-md border">
                {/* Offset Dialog.Body’s padding when the column labels stick to its top edge. */}
                <div className="bg-surface-section text-muted-foreground sticky -top-4 z-10 flex items-center gap-3 rounded-t-md px-3 py-2 text-xs">
                  <span className="flex-1" role="status">{t("{selected} of {count} selected", { selected: selections.length, count: available.length })}</span>
                  <span className="w-28 text-center">{t("Import history")}</span>
                  <span className="w-8 text-center">{t("Folder")}</span>
                </div>
                <ul className="divide-y">
                  {available.map(({ agent, root, draft, replacing }) => {
                    const checked = Boolean(draft?.selected);
                    const name = agents[agent];
                    return (
                      <li key={agent} className="flex scroll-mt-12 items-center gap-3 px-3 py-2 last:rounded-b-md hover:bg-accent/50 data-[selected=true]:bg-primary/5"
                        data-selected={checked}>
                        <label className="flex min-w-0 flex-1 cursor-pointer items-center gap-3">
                          <Checkbox checked={checked} disabled={disabled} aria-label={name}
                            onCheckedChange={value => setDrafts(previous => ({
                              ...previous, [agent]: { root, selected: value === true, history: false, custom: Boolean(draft?.custom) },
                            }))} />
                          <span className="flex min-w-0 flex-col gap-0.5">
                            <span className="flex items-center gap-2 font-medium">
                              {name}
                              {replacing && <Badge size="sm" color="warning" text={t("Replace connection")} />}
                            </span>
                            <span className="truncate text-xs text-muted-foreground" title={root}>{root}</span>
                          </span>
                        </label>
                        <div className="flex w-28 justify-center">
                          <Switch size="sm" aria-label={t("Import history for {agent}", { agent: name })}
                            disabled={disabled || !checked} checked={checked && Boolean(draft?.history)}
                            onCheckedChange={history => {
                              if (draft?.selected) setDrafts(previous => ({ ...previous, [agent]: { ...draft, history } }));
                            }} />
                        </div>
                        {folderButton(agent)}
                      </li>
                    );
                  })}
                </ul>
              </div>
            )}
            {addManually && <div className="self-start">{addManually}</div>}
          </>)}
        </Dialog.Body>
      </Dialog>
    </DialogState>
  );
}

function ConnectionStatus({ source }: { source?: Source }) {
  const { t } = useDesktopLocale();
  const progress = source?.preparation;
  if (!source) return <Badge role="status" text={t("Disconnected")} color="filled" />;
  if (progress || source.pending) {
    const label = progress?.filesTotal != null
      ? t("Preparing connection · {scanned}/{total} files", { scanned: progress.filesScanned, total: progress.filesTotal })
      : t(progress ? "Preparing connection…" : "Importing…");
    return <Badge role="status" text={label} color="info" />;
  }
  if (source.importError) return <Badge role="status" text={t(importErrors[source.importError])} color="error" />;
  return <Badge role="status" text={t("Connected")} color="success" />;
}
