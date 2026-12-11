import { useEffect, useRef, useState } from "react";
import Link from "next/link";
import { Badge } from "@/src/components/design-system/Badge/Badge";
import { Button } from "@/src/components/ui/button";
import { Card, CardContent } from "@/src/components/ui/card";
import { Input } from "@/src/components/ui/input";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import { invoke } from "@/src/confuse/native";
import {
  agents, errorMessage, Field, HarborError, HarborPage, isDomestic, Loading, modelCompatible, Picker,
  providers, routePart, sharesModelKey, useHarbor, useHarborRoute,
  type Agent, type Doctor, type Preview, type Provider, type Settings, type Source,
} from "./shared";

const steps = ["Choose tasks", "Configure runner", "Review and start"];
const supportedDatasets = ["terminal-bench/terminal-bench@5", "swe-bench/swe-bench-verified@2"];
type SourceKind = "smoke" | "registry" | "local";

function discardPreview(project: string, id: string) {
  void invoke("harbor.discard-preview", { project, id }).catch(() => {});
}

export function HarborWizard() {
  const { router, project } = useHarborRoute();
  const dataset = routePart(router.query.dataset);
  if (!router.isReady || !project) return <HarborPage title="Harbor"><Loading /></HarborPage>;
  return <Wizard key={project + dataset} initialDataset={dataset} />;
}

function Wizard({ initialDataset }: { initialDataset: string }) {
  const { t } = useDesktopLocale();
  const { router, project, root } = useHarborRoute();
  const [step, setStep] = useState(0);
  const [kind, setKind] = useState<SourceKind>(initialDataset ? "registry" : "smoke");
  const [dataset, setDataset] = useState(initialDataset);
  const [source, setSource] = useState<Source>();
  const [selected, setSelected] = useState<string[]>([]);
  const [taskQuery, setTaskQuery] = useState("");
  const [preview, setPreview] = useState<Preview>();
  const [name, setName] = useState("");
  const [agent, setAgent] = useState<Agent>("oracle");
  const [provider, setProvider] = useState<Provider>("docker");
  const [model, setModel] = useState("");
  const [attempts, setAttempts] = useState(1);
  const [concurrency, setConcurrency] = useState(1);
  const [share, setShare] = useState(false);
  const [bind, setBind] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const heading = useRef<HTMLHeadingElement>(null);
  const mounted = useRef(false);
  const startingPreview = useRef("");
  const request = useRef<{ preview: string; id: string } | undefined>(undefined);
  const settings = useHarbor<Settings>("harbor.settings", { project }, step > 0);
  const docker = useHarbor<Doctor>("harbor.doctor", { project }, step > 0 && provider === "docker");
  const profile = settings.value?.profiles.find(item => item.provider === provider);
  const models = settings.value?.models.filter(item => modelCompatible(item, agent)) ?? [];
  const selection = models.find(item => item.id === model);
  const domestic = isDomestic(provider);
  const incompatible = domestic && preview?.tasks.some(item => !item.domestic);
  const templateNeeded = domestic && !preview?.bindings.includes(provider);
  const connectionReady = provider === "docker" ? docker.value?.docker === "ready" : Boolean(profile?.profile?.verifiedAt);
  const title = t("New Harbor run");

  useEffect(() => { heading.current?.focus(); }, [step]);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  const previewId = preview?.id;
  useEffect(() => {
    if (!previewId) return;
    return () => {
      if (startingPreview.current !== previewId) discardPreview(project, previewId);
    };
  }, [project, previewId]);

  function go(next: number) {
    setError("");
    setStep(next);
  }

  function switchKind(value: SourceKind) {
    setKind(value);
    setSource(undefined);
    setPreview(undefined);
    setSelected([]);
    setError("");
  }

  async function load() {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      const value = kind === "local" ?
        await invoke<Source | null>("desktop.harbor-pick-source", { project }) :
        await invoke<Source>("harbor.prepare-source", { project, kind, dataset });
      if (value) {
        setSource(value);
        setSelected(value.tasks.slice(0, 1));
        setTaskQuery("");
        setPreview(undefined);
        setName(value.kind === "smoke" ? t("Oracle smoke test") : value.label);
      }
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setBusy(false); }
  }

  async function prepare() {
    if (!source || !selected.length || busy) return;
    if (preview) { go(1); return; }
    setError("");
    setBusy(true);
    try {
      const prepared = await invoke<Preview>("harbor.preview", { project, sourceId: source.id, tasks: selected });
      if (!mounted.current) {
        discardPreview(project, prepared.id);
        return;
      }
      setPreview(prepared);
      setBind(false);
      go(1);
    } catch (cause) { setError(errorMessage(cause)); }
    finally { setBusy(false); }
  }

  async function launch() {
    if (!preview || busy) return;
    if (request.current?.preview !== preview.id) {
      request.current = { preview: preview.id, id: crypto.randomUUID() };
    }
    startingPreview.current = preview.id;
    setBusy(true);
    setError("");
    try {
      const run = await invoke<{ id: string }>("harbor.start", {
        project, requestId: request.current.id, previewId: preview.id, name, provider, agent, modelId: model,
        attempts, concurrency, allowModelKey: share, bindTemplate: bind,
      });
      if (mounted.current) await router.push(root + "/" + run.id);
    } catch (cause) {
      if (mounted.current) setError(errorMessage(cause));
      else discardPreview(project, preview.id);
    } finally {
      startingPreview.current = "";
      setBusy(false);
    }
  }

  const limitsValid = attempts >= 1 && attempts <= 5 && concurrency >= 1 && concurrency <= 16 &&
    concurrency <= (preview?.tasks.length ?? 0) * attempts && (preview?.tasks.length ?? 0) * attempts <= 128;
  const runnable = Boolean(name.trim() && connectionReady && !incompatible && limitsValid && (agent === "oracle" || selection));
  const shownTasks = source?.tasks.filter(task => task.toLowerCase().includes(taskQuery.trim().toLowerCase())) ?? [];

  return (
    <HarborPage title={title} trail={[{ name: "Harbor", href: root }, { name: title }]}>
      <div className="mx-auto max-w-4xl space-y-4">
        <ol aria-label={t("Run setup steps")} className="flex flex-wrap items-center gap-2">
          {steps.map((label, index) => <li key={label} aria-current={step === index ? "step" : undefined}>
            <Badge text={t(label)} color={step === index ? "filled" : undefined} />
          </li>)}
        </ol>
        <Card>
          <CardContent className="space-y-4 pt-5">
            <h2 ref={heading} tabIndex={-1} className="text-base font-medium">{t(steps[step]!)}</h2>
            {step === 0 && (
              <fieldset className="space-y-4" disabled={busy}>
                <Picker id="harbor-source" label={t("Task source")} value={kind} onChange={value => switchKind(value as SourceKind)}
                  options={[{ value: "smoke", label: t("Oracle smoke test") }, { value: "registry", label: t("Public Harbor registry") },
                    { value: "local", label: t("Local task or dataset") }]} />
                {kind === "registry" && (
                  <Field id="harbor-registry" label={t("Dataset and version")}>
                    <Input id="harbor-registry" value={dataset} maxLength={160} list="harbor-pinned-datasets"
                      placeholder="organization/dataset@version"
                      onChange={event => { setDataset(event.target.value); setSource(undefined); setPreview(undefined); }} />
                    <datalist id="harbor-pinned-datasets">
                      {supportedDatasets.map(value => <option key={value} value={value} />)}
                    </datalist>
                  </Field>
                )}
                {kind === "smoke" && <p className="text-muted-foreground text-sm">{t("Run a one-task sanity check that writes and verifies a text file.")}</p>}
                <Button type="button" variant="outline" disabled={kind === "registry" && !dataset.trim()}
                  onClick={() => void load()}>{t(kind === "local" ? "Choose folder…" : "Load tasks")}</Button>
                {source && (
                  <div className="space-y-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-medium">{source.label}</span>
                      {source.revision && <Badge text={source.revision.length > 20 ? source.revision.slice(0, 20) + "…" : source.revision} />}
                      <span className="text-muted-foreground text-sm">{t("{selected} of {total} tasks selected", { selected: selected.length, total: source.tasks.length })}</span>
                    </div>
                    {source.tasks.length > 6 && <Field id="harbor-task-search" label={t("Find tasks")}>
                      <Input id="harbor-task-search" type="search" value={taskQuery} onChange={event => setTaskQuery(event.target.value)} />
                    </Field>}
                    <div className="max-h-56 space-y-1 overflow-auto rounded-md border p-2">
                      {!shownTasks.length && <p className="text-muted-foreground text-sm">{t("No matching tasks")}</p>}
                      {shownTasks.slice(0, 200).map(task => <label className="flex min-w-0 items-center gap-2 rounded px-2 py-1 text-sm" key={task}>
                        <input type="checkbox" checked={selected.includes(task)} className="accent-primary"
                          disabled={selected.length === 64 && !selected.includes(task)}
                          onChange={event => {
                            setPreview(undefined);
                            setSelected(previous => event.target.checked ? [...previous, task] : previous.filter(item => item !== task));
                          }} />
                        <span className="break-all">{task}</span>
                      </label>)}
                    </div>
                    {shownTasks.length > 200 && <p className="text-muted-foreground text-sm">{t("Use search to find additional tasks.")}</p>}
                  </div>
                )}
              </fieldset>
            )}
            {step === 1 && (
              <fieldset className="space-y-4" disabled={busy}>
                <Field id="harbor-name" label={t("Run name")}><Input id="harbor-name" value={name} maxLength={120}
                  onChange={event => setName(event.target.value)} /></Field>
                <div className="grid gap-3 sm:grid-cols-2">
                  <Picker id="harbor-agent" label={t("Agent")} value={agent}
                    onChange={value => { setAgent(value as Agent); setModel(""); setShare(false); }}
                    options={Object.entries(agents).map(([value, label]) => ({ value, label: t(label) }))} />
                  <Picker id="harbor-provider" label={t("Environment")} value={provider}
                    onChange={value => { setProvider(value as Provider); setBind(false); setShare(false); }}
                    options={Object.entries(providers).map(([value, label]) => ({ value, label: t(label) }))} />
                </div>
                {settings.pending && <Loading />}
                {settings.error && <HarborError error={settings.error} retry={settings.refresh} />}
                {agent !== "oracle" && <Picker id="harbor-model" label={t("Model connection")} value={model}
                  onChange={value => { setModel(value); setShare(false); }}
                  options={[{ value: "", label: t("Choose a model connection") },
                    ...models.map(item => ({ value: item.id, label: item.name + " · " + item.model }))]} />}
                {agent !== "oracle" && settings.value && !models.length &&
                  <p className="text-muted-foreground text-sm">{t("Configure a compatible project or organization model connection in Confuse settings.")}</p>}
                <div className="grid gap-3 sm:grid-cols-2">
                  <Field id="harbor-attempts" label={t("Attempts per task")}><Input id="harbor-attempts" type="number" min={1} max={5}
                    value={attempts || ""} onChange={event => setAttempts(Number(event.target.value))} /></Field>
                  <Field id="harbor-concurrency" label={t("Concurrent trials")}><Input id="harbor-concurrency" type="number" min={1} max={16}
                    value={concurrency || ""} onChange={event => setConcurrency(Number(event.target.value))} /></Field>
                </div>
                {!limitsValid && <HarborError error="Choose valid attempts and concurrency for a maximum of 128 trials." />}
                {incompatible && <HarborError error="Choose another environment. Domestic templates require a single Linux container with public networking and a shared verifier." />}
                {provider === "docker" && docker.pending && <Loading />}
                {provider === "docker" && docker.value && (connectionReady ?
                  <Badge text={t("Docker is ready")} /> : <HarborError error="Start Docker Desktop and check Docker Compose." retry={docker.refresh} />)}
                {provider === "docker" && docker.error && <HarborError error={docker.error} retry={docker.refresh} />}
                {provider !== "docker" && <div className="flex flex-wrap items-center gap-2">
                  <Badge text={t(connectionReady ? "Credentials verified" : "Credentials need verification")} />
                  <Button type="button" variant="outline" size="sm" asChild><Link href={root + "/settings"}>{t("Sandbox settings")}</Link></Button>
                  <Button type="button" variant="ghost" size="sm" onClick={settings.refresh}>{t("Refresh")}</Button>
                </div>}
              </fieldset>
            )}
            {step === 2 && preview && (
              <div className="space-y-4">
                <dl className="grid grid-cols-2 gap-3 text-sm sm:grid-cols-3">
                  {[[t("Run name"), name], [t("Agent"), t(agents[agent])], [t("Environment"), t(providers[provider])],
                    [t("Task source"), preview.label], [t("Registry revision"), preview.revision ?? "—"],
                    [t("Trials"), preview.tasks.length * attempts]].map(([label, value]) =>
                    <div key={label} className="min-w-0"><dt className="text-muted-foreground">{label}</dt><dd className="break-all">{value}</dd></div>)}
                </dl>
                {preview.kind === "local" && provider !== "docker" &&
                  <p className="text-muted-foreground text-sm">{t("The selected task files will be uploaded to the chosen cloud sandbox.")}</p>}
                {domestic && <div className="space-y-2 rounded-md border p-3 text-sm">
                  <p className="font-medium">{t("Prebuilt template binding")}</p>
                  <p className="break-all">{profile?.profile?.region} · {profile?.profile?.template}</p>
                  <ul className="max-h-44 space-y-2 overflow-auto text-xs">
                    {preview.tasks.map(task => <li key={task.name} className="space-y-0.5 break-all">
                      <p className="font-medium">{task.name}</p>
                      <p>{t("Environment fingerprint")} <code>{task.fingerprint}</code></p>
                      {task.digest && <p>{t("Image digest")} <code>{task.digest}</code></p>}
                    </li>)}
                  </ul>
                  {templateNeeded ? <label className="flex items-start gap-2">
                    <input type="checkbox" className="accent-primary mt-1" checked={bind} onChange={event => setBind(event.target.checked)} />
                    <span>{t("I confirm that the template matches each listed task environment. If an image digest is listed, the template includes it in /etc/confuse-image-digest.")}</span>
                  </label> : <Badge text={t("Template already bound")} />}
                </div>}
                {sharesModelKey(agent) && <label className="flex items-start gap-2 rounded-md border p-3 text-sm">
                  <input type="checkbox" className="accent-primary mt-1" checked={share} onChange={event => setShare(event.target.checked)} />
                  <span>{t("Allow {agent} to use this model API key inside the sandbox for this run.", { agent: t(agents[agent]) })}</span>
                </label>}
              </div>
            )}
            {error && <HarborError error={error} />}
            {busy && <p role="status" className="text-muted-foreground text-sm">{t(step === 0 ? "Preparing tasks…" : "Starting Harbor run…")}</p>}
            <div className="flex flex-wrap justify-between gap-2 border-t pt-4">
              {step === 0 ? <Button asChild variant="outline"><Link href={root}>{t("Cancel")}</Link></Button> :
                <Button type="button" variant="outline" disabled={busy} onClick={() => go(step - 1)}>{t("Back")}</Button>}
              {step === 0 && <Button disabled={!source || !selected.length || busy} onClick={() => void prepare()}>{t("Next")}</Button>}
              {step === 1 && <Button disabled={!runnable || busy} onClick={() => go(2)}>{t("Review run")}</Button>}
              {step === 2 && <Button disabled={!runnable || busy || (templateNeeded && !bind) || (sharesModelKey(agent) && !share)}
                onClick={() => void launch()}>{t("Start Harbor run")}</Button>}
            </div>
          </CardContent>
        </Card>
      </div>
    </HarborPage>
  );
}
