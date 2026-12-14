import { useState, type ComponentPropsWithoutRef } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Blocks, ChevronDown } from "@langfuse/icons";
import { Button } from "@/src/components/ui/button";
import {
  Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle, DialogTrigger,
} from "@/src/components/ui/dialog";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import { invoke } from "@/src/confuse/native";
import { api } from "@/src/utils/api";
import { packageIdentity, packageToggle, pendingGrant, type Catalog, type Connection, type Evaluator, type PluginPackage } from "./definition";

export function PluginSelect({ className, ...props }: ComponentPropsWithoutRef<"select">) {
  return (
    <div className={"relative min-w-0 " + (className ?? "")}>
      <select {...props} className="border-input bg-background h-8 w-full min-w-0 appearance-none truncate bg-none rounded-md border pr-8 pl-2 text-sm focus-visible:ring-ring focus-visible:ring-2" />
      <ChevronDown size="base" color="tertiary" aria-hidden __rawClassName="pointer-events-none absolute top-1/2 right-2 -translate-y-1/2" />
    </div>
  );
}

export function usePluginCatalog(project: string) {
  return useQuery({
    queryKey: ["evaluator-plugins", project], enabled: Boolean(project),
    queryFn: () => invoke<Catalog>("plugins.list", { project }),
    retry: false, refetchOnMount: "always",
  });
}

type Action = "desktop.pick-plugin" | "plugins.enable" | "plugins.disable" | "plugins.authorize" | "plugins.revoke" | "plugins.uninstall";
type RunAction = (channel: Action, payload?: object) => Promise<void>;

function ModelPermission({ pkg, evaluator, connections, run }: {
  pkg: PluginPackage; evaluator: Evaluator; connections: Catalog["connections"]; run: RunAction;
}) {
  const { t } = useDesktopLocale();
  const grant = evaluator.authorization;
  const [selected, setSelected] = useState<Connection>();
  const pending = pendingGrant(selected, connections);
  const current = connections.find((item) => item.id === grant?.connectionId);
  const target = { ...packageIdentity(pkg), evaluatorId: evaluator.id };
  return (
    <div className="flex min-w-0 flex-col gap-2">
      {grant && (
        <div className="flex flex-wrap items-center gap-2">
          <span className="min-w-0 flex-1 break-words">
            {grant.valid ? t("Authorized model") : t("Authorization expired")} · {current?.name ?? grant.connectionId} · {grant.model}
          </span>
          <Button size="sm" variant="outline" onClick={() => void run("plugins.revoke", target)}>{t("Revoke")}</Button>
        </div>
      )}
      <p className="text-muted-foreground text-xs">
        {t("Allow this evaluator to send the current sample to the selected model once per evaluation, including automatic runs. Model charges may apply.")}
      </p>
      {connections.length === 0 ? (
        <p className="text-sm">{t("Configure a model connection in project settings first.")}</p>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          <PluginSelect className="flex-1 basis-48" value={pending?.connectionId ?? ""}
            aria-label={t("Model connection for {name}", { name: evaluator.name })}
            onChange={(event) => setSelected(connections.find((item) => item.id === event.target.value))}>
            <option value="">{t("Select a model connection")}</option>
            {connections.map((item) => (
              <option key={item.id} value={item.id}>{item.name} · {item.model}</option>
            ))}
          </PluginSelect>
          <Button variant="outline" disabled={!pending || (grant?.valid && grant.connectionId === pending.connectionId)}
            onClick={() => {
              if (pending) void run("plugins.authorize", { ...target, ...pending });
            }}>
            {grant?.valid ? t("Change authorization") : t("Authorize")}
          </Button>
        </div>
      )}
      {selected && !pending && (
        <p role="alert" className="text-destructive text-sm">{t("The connection changed. Check its settings and select it again.")}</p>
      )}
    </div>
  );
}

function PackageRow({ pkg, connections, run }: { pkg: PluginPackage; connections: Catalog["connections"]; run: RunAction }) {
  const { t } = useDesktopLocale();
  const [confirming, confirm] = useState(false);
  const target = packageIdentity(pkg);
  const toggle = packageToggle(pkg);
  return (
    <section className="flex flex-col gap-3 py-4 first:pt-0" aria-label={pkg.name}>
      <div className="flex flex-wrap items-start gap-2">
        <div className="min-w-0 flex-1">
          <h3 className="break-words font-bold">{pkg.name} <span className="font-normal">v{pkg.version}</span></h3>
          <p className="text-muted-foreground break-words text-xs">{pkg.publisher && pkg.publisher + " · "}{pkg.id} · {pkg.enabled ? t("Enabled") : t("Disabled")}</p>
        </div>
        {toggle && <Button variant={pkg.enabled ? "secondary" : "default"} onClick={() => void run(toggle, target)}>
          {pkg.enabled ? t("Disable") : t("Enable")}
        </Button>}
        <Button variant="outline" onClick={() => confirm(true)}>{t("Uninstall")}</Button>
      </div>
      {pkg.unavailable && (
        <p role="alert" className="text-destructive text-sm">{t("This package is damaged or incompatible. Uninstall it and reinstall a verified copy.")}</p>
      )}
      {confirming && (
        <div role="alert" className="bg-muted flex flex-wrap items-center gap-2 rounded-md p-3">
          <p className="min-w-40 flex-1 text-sm">{t("Remove this version from this Mac? Evaluators pinned to it will stop running.")}</p>
          <Button variant="outline" onClick={() => confirm(false)}>{t("Cancel")}</Button>
          <Button variant="destructive" onClick={() => void run("plugins.uninstall", target)}>{t("Confirm uninstall")}</Button>
        </div>
      )}
      {pkg.description && <p className="break-words text-sm">{pkg.description}</p>}
      <details className="text-muted-foreground text-xs">
        <summary className="cursor-pointer">SHA-256 · {pkg.digest.slice(0, 12)}…</summary>
        <code className="select-text break-all">{pkg.digest}</code>
      </details>
      {!pkg.unavailable && pkg.evaluators.map((evaluator) => (
        <div className="flex flex-col gap-1.5 border-l-2 pl-3" key={evaluator.id}>
          <p className="break-words text-sm font-medium">{evaluator.name}
            <span className="text-muted-foreground text-xs"> · {evaluator.mode === "offline" ? t("Offline") : t("Model access")}</span>
          </p>
          {evaluator.description && <p className="text-muted-foreground break-words text-xs">{evaluator.description}</p>}
          {evaluator.mode === "model" && pkg.enabled &&
            <ModelPermission pkg={pkg} evaluator={evaluator} connections={connections} run={run} />}
        </div>
      ))}
    </section>
  );
}

function ManagerBody({ project }: { project: string }) {
  const { t } = useDesktopLocale();
  const catalog = usePluginCatalog(project);
  const cache = useQueryClient();
  const utils = api.useUtils();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [installed, setInstalled] = useState<PluginPackage>();
  const run: RunAction = async (channel, payload = {}) => {
    setBusy(true);
    setError("");
    setInstalled(undefined);
    try {
      const result = await invoke<PluginPackage | boolean | null>(channel, { project, ...payload });
      if (result === null) return;
      if (typeof result === "object") setInstalled(result);
      await Promise.all([
        cache.invalidateQueries({ queryKey: ["evaluator-plugins"] }),
        utils.evalsV2.invalidate(),
      ]);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
      await catalog.refetch();
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <div className="flex flex-col gap-2 border-y px-5 py-3">
        <div className="flex flex-wrap items-center gap-3">
          <p className="text-muted-foreground min-w-40 flex-1 text-xs">
            {t("Install a .confuse-plugin file. New versions stay disabled until enabled. Select a new version in the editor to update an evaluator.")}
          </p>
          <Button variant="outline" disabled={busy} onClick={() => void run("desktop.pick-plugin")}>{t("Install from file…")}</Button>
        </div>
        {installed && <p role="status" className="break-words text-sm">{t("Installed {name} v{version}", { name: installed.name, version: installed.version })}</p>}
        {error && <p role="alert" className="text-destructive break-words text-sm">{t("Plugin action failed.")} {error}</p>}
      </div>
      <DialogBody className="min-h-0 px-5">
        {catalog.isPending && <p role="status">{t("Loading plugins…")}</p>}
        {catalog.isError && <div role="alert">{t("Could not load plugins.")} <Button variant="outline" onClick={() => void catalog.refetch()}>{t("Retry")}</Button></div>}
        {catalog.data?.packages.length === 0 && <p role="status" className="text-muted-foreground py-6 text-center">{t("No plugins installed")}</p>}
        <fieldset className="min-w-0 divide-y" disabled={busy} aria-busy={busy}>
          {catalog.data?.packages.map((pkg) => (
            <PackageRow key={pkg.digest} pkg={pkg} connections={catalog.data.connections} run={run} />
          ))}
        </fieldset>
      </DialogBody>
    </>
  );
}

export function PluginManager({ project }: { project: string }) {
  const { t } = useDesktopLocale();
  return (
    <Dialog key={project}>
      <DialogTrigger asChild>
        <Button variant="outline" className="gap-1.5" disabled={!project}>
          <Blocks size="base" aria-hidden />{t("Plugins")}
        </Button>
      </DialogTrigger>
      <DialogContent size="md" className="text-sm">
        <DialogHeader className="p-5">
          <DialogTitle>{t("Evaluator plugins")}</DialogTitle>
          <DialogDescription>{t("Installation is local to this Mac. Enable plugins and grant model access separately for each project.")}</DialogDescription>
        </DialogHeader>
        <ManagerBody project={project} />
      </DialogContent>
    </Dialog>
  );
}
