import { useState } from "react";
import { toast } from "sonner";
import { Badge } from "@/src/components/design-system/Badge/Badge";
import { Button } from "@/src/components/ui/button";
import { Card, CardContent, CardHeader, CardTitle } from "@/src/components/ui/card";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "@/src/components/ui/dialog";
import { Input } from "@/src/components/ui/input";
import { useDesktopLocale } from "@/src/confuse/DesktopLocale";
import { invoke } from "@/src/confuse/native";
import { errorMessage, Field, HarborError, HarborPage, Loading, Picker, providers, useHarbor,
  useHarborRoute, useRunFormat, type Doctor, type Profile, type Settings } from "./shared";

const doctorLabels = {
  ready: "Docker is ready",
  "missing-cli": "Install Docker Desktop to run tasks locally.",
  "engine-offline": "Start Docker Desktop and wait for its engine to become available.",
  "missing-compose": "Install the Docker Compose plugin to run tasks locally.",
};

const descriptions = {
  modal: "Use a Modal token ID and token secret from your workspace.",
  daytona: "Use a Daytona API key with access to your workspace.",
  e2b: "Use an E2B API key from your team.",
  aliyun: "Use an Agent Sandbox Flash Edition key for the same team and region as the template.",
  tencent: "Use an Agent Sandbox E2B key and the sandbox tool name.",
  volcengine: "Use a Beijing AgentKit API key and a template with E2B compatibility enabled.",
};

function ProfileCard({ profile, project, refresh }: { profile: Profile; project: string; refresh: () => void }) {
  const { t } = useDesktopLocale();
  const { date } = useRunFormat();
  const { provider } = profile;
  const [region, setRegion] = useState(profile.profile?.region || profile.regions[0] || "");
  const [template, setTemplate] = useState(profile.profile?.template || "");
  const [secrets, setSecrets] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState("");
  const [error, setError] = useState("");
  const [confirm, setConfirm] = useState(false);
  const changed = Object.values(secrets).some(Boolean) ||
    region !== (profile.profile?.region ?? "") || template !== (profile.profile?.template ?? "");

  async function action(name: "save" | "test" | "remove") {
    setError("");
    setBusy(name);
    try {
      if (name === "save") {
        const result = await invoke<{ cleanupPending?: boolean }>("harbor.save-profile", { project, provider, region, template, secrets });
        setSecrets({});
        if (result.cleanupPending) {
          toast.warning(t("Sandbox credentials saved. Older Keychain entries are pending cleanup."));
        } else {
          toast.success(t("Sandbox credentials saved"));
        }
      } else if (name === "test") {
        await invoke("harbor.test-profile", { project, provider });
        toast.success(t("Sandbox credentials verified"));
      } else {
        const result = await invoke<{ cleanupPending: boolean }>("harbor.remove-profile", { project, provider });
        setConfirm(false);
        setSecrets({});
        if (result.cleanupPending) {
          toast.warning(t("Sandbox profile removed. Its Keychain entry is pending cleanup."));
        } else {
          toast.success(t("Sandbox credentials removed"));
        }
      }
    } catch (cause) {
      setError(errorMessage(cause));
    } finally {
      setBusy("");
      refresh();
    }
  }

  return (
    <Card>
      <CardHeader className="space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <CardTitle className="text-base">{t(providers[provider])}</CardTitle>
          <Badge text={t(profile.profile?.verifiedAt ? "Credentials verified" : profile.hasCredentials ? "Credentials saved" : "No credentials")} />
        </div>
        <p className="text-muted-foreground text-sm">{t(descriptions[provider])}</p>
        {profile.profile?.verifiedAt && <p className="text-muted-foreground text-xs">
          {t("Verified on {date}", { date: date(profile.profile.verifiedAt) })}
        </p>}
      </CardHeader>
      <CardContent>
        <form className="space-y-3" onSubmit={event => { event.preventDefault(); void action("save"); }}>
          {profile.regions.length > 0 && (
            <div className="grid gap-3 sm:grid-cols-2">
              <Picker id={provider + "-region"} label={t("Region")} value={region} onChange={setRegion}
                options={profile.regions.map(value => ({ value, label: value }))} />
              <Field id={provider + "-template"} label={t(provider === "tencent" ? "Sandbox tool name" : "Prebuilt template ID")}>
                <Input id={provider + "-template"} value={template} maxLength={160} required
                  onChange={event => setTemplate(event.target.value)} />
              </Field>
            </div>
          )}
          {profile.fields.map(field => (
            <Field key={field} id={provider + "-" + field} label={field === "CONFUSE_SANDBOX_KEY" ? t("Sandbox API key") : field}>
              <Input id={provider + "-" + field} type="password" autoComplete="off" spellCheck={false} maxLength={4096}
                value={secrets[field] ?? ""} required={!profile.hasCredentials || region !== profile.profile?.region}
                placeholder={profile.hasCredentials ? t("Saved in macOS Keychain") : undefined}
                onChange={event => setSecrets(previous => ({ ...previous, [field]: event.target.value }))} />
            </Field>
          ))}
          {error && <HarborError error={error} />}
          <div className="flex flex-wrap gap-2">
            <Button type="submit" disabled={Boolean(busy) || (profile.hasCredentials && !changed)}>
              {t(busy === "save" ? "Saving…" : "Save credentials")}
            </Button>
            <Button variant="outline" type="button" disabled={Boolean(busy) || !profile.hasCredentials || changed}
              onClick={() => void action("test")}>{t(busy === "test" ? "Checking…" : "Check connection")}</Button>
            {profile.hasCredentials && (
              <Dialog open={confirm} onOpenChange={setConfirm}>
                <DialogTrigger asChild><Button variant="ghost" type="button" disabled={Boolean(busy)}>{t("Remove credentials")}</Button></DialogTrigger>
                <DialogContent>
                  <DialogHeader><DialogTitle>{t("Remove credentials")}</DialogTitle>
                    <DialogDescription>{t("Remove this project's sandbox credentials from macOS Keychain?")}</DialogDescription></DialogHeader>
                  <DialogFooter>
                    <Button variant="outline" onClick={() => setConfirm(false)}>{t("Back")}</Button>
                    <Button variant="destructive" disabled={Boolean(busy)} onClick={() => void action("remove")}>{t("Remove credentials")}</Button>
                  </DialogFooter>
                </DialogContent>
              </Dialog>
            )}
          </div>
        </form>
      </CardContent>
    </Card>
  );
}

export function HarborSettings() {
  const { t } = useDesktopLocale();
  const { project, root } = useHarborRoute();
  const settings = useHarbor<Settings>("harbor.settings", { project }, Boolean(project));
  const doctor = useHarbor<Doctor>("harbor.doctor", { project }, Boolean(project && settings.value?.runtime));
  const title = t("Sandbox settings");
  return (
    <HarborPage title={title} trail={[{ name: "Harbor", href: root }, { name: title }]}>
      <div className="mx-auto max-w-5xl space-y-4">
        <Card>
          <CardHeader><CardTitle className="text-base">{t("Local Docker")}</CardTitle></CardHeader>
          <CardContent className="flex flex-wrap items-center gap-2">
            {doctor.pending && <Loading />}
            {doctor.error && <HarborError error={doctor.error} />}
            {doctor.value && <p className="flex-1 text-sm">{t(doctorLabels[doctor.value.docker])}</p>}
            {settings.value && !settings.value.runtime && <HarborError error="The bundled Harbor runtime is unavailable." />}
            <Button type="button" variant="outline" onClick={doctor.refresh} disabled={doctor.pending || !settings.value?.runtime}>
              {t("Check Docker")}
            </Button>
          </CardContent>
        </Card>
        <p className="text-muted-foreground text-sm">{t("Cloud credentials apply to this project. Connection checks read the provider API. Run readiness is checked against the selected task and template.")}</p>
        {settings.pending && <Loading />}
        {settings.error && <HarborError error={settings.error} retry={settings.refresh} />}
        <div className="grid gap-3 lg:grid-cols-2">
          {settings.value?.profiles.map(profile => <ProfileCard key={project + profile.provider + (profile.profile?.generation ?? "")}
            project={project} profile={profile} refresh={settings.refresh} />)}
        </div>
      </div>
    </HarborPage>
  );
}
