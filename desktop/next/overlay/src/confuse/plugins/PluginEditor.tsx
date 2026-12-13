import { useEffect, useId, type ReactNode } from "react";
import { useStore } from "zustand";
import { Button } from "@/src/components/ui/button";
import { Input } from "@/src/components/ui/input";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import type { EvaluatorSetupStore } from "@/src/features/evals/v2/store/evaluatorSetupStore/evaluatorSetupStore";
import { isConfigured, pluginKey, pluginOptions, pluginTestAccess, selectPlugin, type Field, type FieldValue, type PluginDefinition } from "./definition";
import { PluginManager, PluginSelect, usePluginCatalog } from "./PluginManager";

function ConfigField({ field, value, change }: {
  field: Field; value?: FieldValue; change: (value?: FieldValue) => void;
}) {
  const { t } = useDesktopLocale();
  const id = useId();
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <label htmlFor={id} className="break-words text-sm">{field.label}{field.required && " *"}</label>
      {field.type === "enum" || field.type === "boolean" ? (
        <PluginSelect id={id} value={String(value ?? "")} required={field.required}
          onChange={(event) => {
            const raw = event.target.value;
            change(raw === "" ? undefined : field.type === "boolean" ? raw === "true" : raw);
          }}>
          <option value="">{t("Select a value")}</option>
          {field.type === "boolean" ? <>
            <option value="true">{t("Yes")}</option>
            <option value="false">{t("No")}</option>
          </> : field.options?.map((option) => <option value={option} key={option}>{option}</option>)}
        </PluginSelect>
      ) : (
        <Input id={id} type={field.type === "number" ? "number" : "text"} step={field.type === "number" ? "any" : undefined}
          value={String(value ?? "")} required={field.required} autoComplete="off"
          onChange={(event) => {
            const { value, valueAsNumber } = event.target;
            change(field.type === "number" ? (Number.isFinite(valueAsNumber) ? valueAsNumber : undefined) : value);
          }} />
      )}
    </div>
  );
}

export function PluginSnapshot({ definition }: { definition: PluginDefinition }) {
  const { t } = useDesktopLocale();
  const { plugin, config } = definition;
  return (
    <div className="min-w-0 space-y-1 text-sm">
      <p className="break-words">{plugin.id} · v{plugin.version} · {plugin.evaluatorId}</p>
      <code className="text-muted-foreground break-all text-xs">{plugin.digest}</code>
      <pre className="bg-muted overflow-auto rounded-md p-2 text-xs whitespace-pre-wrap break-all"
        aria-label={t("Saved plugin configuration")}>{JSON.stringify(config, null, 2)}</pre>
    </div>
  );
}

// Observe the catalog even when the user collapses the editor step.
export function PluginEditor({ project, store, children }: {
  project: string; store: EvaluatorSetupStore; children: (editor: ReactNode) => ReactNode;
}) {
  const { t } = useDesktopLocale();
  const query = usePluginCatalog(project);
  const id = useId();
  const draft = useStore(store, (state) => state.pluginDraft);
  const saved = useStore(store, (state) => state.initialDefinition);
  const selected = draft ? pluginKey(draft.plugin) : "";
  const options = pluginOptions(query.data?.packages ?? []);
  const match = options.find((item) => item.key === selected);
  const access = match?.pkg.enabled && !query.isError
    ? pluginTestAccess(match.evaluator, query.data?.connections ?? []) : undefined;
  const valid = Boolean(draft && match && access && isConfigured(match.evaluator, draft.config));
  const savedModel = saved?.type === "PLUGIN" ? saved.model : undefined;
  const model = access ? match?.evaluator.authorization?.model : savedModel;
  const modelChanged = savedModel && model && model !== savedModel &&
    saved?.type === "PLUGIN" && pluginKey(saved.plugin) === selected;
  useEffect(() => {
    store.setState({ pluginReady: valid, pluginModel: model, pluginTestAccess: access });
  }, [store, valid, draft, model, access]);

  const change = (key: string, value?: FieldValue) => {
    if (!draft) return;
    const config = { ...draft.config, [key]: value };
    if (value === undefined) delete config[key];
    store.setState({ pluginDraft: { ...draft, config }, pluginReady: false });
  };

  return children(
    <div className="flex min-w-0 flex-col gap-3 text-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <label htmlFor={id} className="font-medium">{t("Plugin evaluator")}</label>
        <PluginManager project={project} />
      </div>
      {query.isPending ? <p role="status">{t("Loading plugins…")}</p> : query.isError ? (
        <div role="alert">
          {t("Could not load plugins.")} <Button variant="outline" onClick={() => void query.refetch()}>{t("Retry")}</Button>
        </div>
      ) : (
        <>
          <PluginSelect id={id} value={selected} aria-describedby={match ? id + "-identity" : undefined}
            onChange={(event) => {
              const next = options.find((option) => option.key === event.target.value);
              if (next) store.setState({ pluginDraft: selectPlugin(next.pkg, next.evaluator, draft), pluginReady: false });
            }}>
            <option disabled value="">{t("Select an evaluator")}</option>
            {draft && !match && <option disabled value={selected}>{t("Unavailable version")}</option>}
            {options.map(({ key, pkg, evaluator }) => (
              <option key={key} value={key}>
                {evaluator.name} · v{pkg.version}{pkg.enabled ? "" : " · " + t("Disabled")}
                {options.some((other) => other.key !== key && other.evaluator.name === evaluator.name && other.pkg.version === pkg.version) &&
                  " · " + pkg.id + "/" + evaluator.id}
              </option>
            ))}
          </PluginSelect>
          {!draft && options.length === 0 && <p role="status">{t("Open Plugins to install an evaluator.")}</p>}
          {draft && !match && <>
            <p role="alert">{t("Reinstall the saved plugin or select another version and save your changes.")}</p>
            <PluginSnapshot definition={draft} />
          </>}
          {match && draft && <>
            <div id={id + "-identity"} className="text-muted-foreground space-y-1 break-words text-xs">
              <p className="select-text">{match.pkg.id} / {match.evaluator.id} · <span title={match.pkg.digest}>SHA-256 {match.pkg.digest.slice(0, 12)}…</span></p>
              {match.evaluator.description && <p>{match.evaluator.description}</p>}
            </div>
            {!match.pkg.enabled ? <p role="alert">{t("Enable this version in Plugins before testing or saving.")}</p>
              : !access ? <p role="alert">{t("Authorize a model in Plugins before testing or saving.")}</p>
              : <p className="text-muted-foreground break-words text-xs">
                {match.evaluator.mode === "offline" ? t("Offline") :
                  [t("Authorized model"), query.data?.connections.find((item) =>
                    item.id === match.evaluator.authorization?.connectionId)?.name, model].join(" · ")}
              </p>}
            {modelChanged && <p role="status" className="break-words text-sm">
              {t("The authorized model changed from {previous} to {current}. Save a new version to resume automatic runs.", {
                previous: savedModel, current: model,
              })}
            </p>}
            {match.evaluator.fields.map((field) => (
              <ConfigField key={field.key} field={field}
                value={Object.hasOwn(draft.config, field.key) ? draft.config[field.key] : undefined}
                change={(value) => change(field.key, value)} />
            ))}
            {!isConfigured(match.evaluator, draft.config) && <p role="status">{t("Complete the required plugin fields.")}</p>}
          </>}
        </>
      )}
    </div>
  );
}
