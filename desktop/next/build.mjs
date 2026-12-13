import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";
import { desktopPages, stageSource } from "./source.mjs";
import { bundleTranscript } from "./transcript.mjs";
import { adaptEvaluatorPlugins } from "./evaluator-plugins.mjs";
import { benchmarkCatalog } from "./overlay/src/features/benchmarks/catalog.mjs";

const root = path.dirname(fileURLToPath(import.meta.url));
const workspace = path.join(root, ".workspace");
const web = path.join(workspace, "web");
const shared = path.join(workspace, "packages/shared");
const icons = path.join(workspace, "packages/icons");
const src = path.join(web, "src");
const overlay = path.join(root, "overlay");

function read(file) { return readFileSync(file, "utf8"); }
function json(file) { return JSON.parse(read(file)); }
function write(file, data) {
  mkdirSync(path.dirname(file), { recursive: true });
  writeFileSync(file, data);
}
function replace(file, before, after) {
  const original = read(file);
  if (original.indexOf(before) === -1 || original.indexOf(before) !== original.lastIndexOf(before)) {
    throw new Error("Langfuse source adaptation did not match once in " + path.relative(src, file));
  }
  write(file, original.replace(before, after));
}
function removeBetween(file, start, end) {
  const original = read(file);
  const from = original.indexOf(start);
  const to = original.indexOf(end, from + start.length);
  if (from === -1 || to === -1) throw new Error("Missing Langfuse source boundary in " + path.relative(src, file));
  write(file, original.slice(0, from) + original.slice(to));
}

stageSource(workspace);
const dependencies = path.join(root, "node_modules");
const moduleSearch = path.join(web, "node_modules");
symlinkSync(dependencies, moduleSearch, "dir");

if (existsSync(overlay)) cpSync(overlay, web, { recursive: true });
cpSync(path.join(root, "next.config.js"), path.join(web, "next.config.js"));
write(path.join(web, "tsconfig.json"), JSON.stringify({
  compilerOptions: {
    target: "es2022", module: "esnext", moduleResolution: "bundler", jsx: "preserve",
    isolatedModules: true, resolveJsonModule: true, noEmit: true,
    paths: { "@/*": ["./*"] },
  },
}, null, 2));
// Next detects TypeScript by the manifest in the app directory.
cpSync(path.join(root, "package.json"), path.join(web, "package.json"));

replace(path.join(src, "utils/api.ts"), "return window.location.origin;", 'return window.location.protocol === "confuse-ui:" ? "" : window.location.origin;');
replace(path.join(src, "components/ui/safe-url.ts"),
  "  getSafeUrl(value, {\n    allowedProtocols: SAFE_IMAGE_PROTOCOLS,\n  });",
  String.raw`  typeof value === "string" &&
  /^confuse-ui:\/\/workspace\/api\/confuse\/media\/[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(value)
    ? value
    : getSafeUrl(value, { allowedProtocols: SAFE_IMAGE_PROTOCOLS });`);
replace(path.join(src, "components/ui/ResizableImage.tsx"),
  "                loader={customLoader}",
  '                loader={customLoader}\n                unoptimized={safeSrc.startsWith("confuse-ui://workspace/api/confuse/media/")}');
replace(path.join(src, "env.mjs"), 'skipValidation: process.env.DOCKER_BUILD === "1",', "skipValidation: true,");
replace(path.join(src, "env.mjs"), "process.env.NEXT_PUBLIC_LANGFUSE_PLAYGROUND_STREAMING_ENABLED_DEFAULT,", '"true",');

const app = path.join(src, "pages/_app.tsx");
replace(app, 'import prexit from "prexit";\n', "");
replace(app, read(app).slice(read(app).lastIndexOf('\nif (\n  process.env.NEXT_RUNTIME')), "\n");
replace(app, 'import { type AppType } from "next/app";',
  'import App, { type AppType } from "next/app";');
replace(app, 'const MyApp: AppType<{ session: Session | null }>', 'const MyApp: AppType<{ session: Session | null; cspNonce?: string }>');
replace(app, 'pageProps: { session, ...pageProps },', 'pageProps: { session, cspNonce, ...pageProps },');
replace(app, '                          attribute="class"', '                          nonce={cspNonce}\n                          attribute="class"');
write(app, 'import { DesktopLocaleProvider } from "@/src/confuse/DesktopLocale";\nimport { DesktopControlsProvider } from "@/src/confuse/DesktopControls";\n' + read(app));
replace(app, '                                    {skipAppLayout ? (\n                                      page\n                                    ) : (\n                                      <AppLayout>{page}</AppLayout>\n                                    )}', `                                    <DesktopLocaleProvider>
                                      <DesktopControlsProvider>
                                        {skipAppLayout ? page : <AppLayout>{page}</AppLayout>}
                                      </DesktopControlsProvider>
                                    </DesktopLocaleProvider>`);
replace(app, 'export default api.withTRPC(MyApp);', `MyApp.getInitialProps = async (context) => {
  const props = await App.getInitialProps(context);
  const cspNonce = context.ctx.req?.headers["x-confuse-nonce"];
  return { ...props, pageProps: { ...props.pageProps, ...(typeof cspNonce === "string" && { cspNonce }) } };
};

export default api.withTRPC(MyApp);`);

const document = path.join(src, "pages/_document.tsx");
replace(document, 'import { Html, Head, Main, NextScript } from "next/document";',
  'import NextDocument, { Html, Head, Main, NextScript, type DocumentContext } from "next/document";');
replace(document, 'function Document()', 'function Document({ nonce }: { nonce?: string })');
replace(document, "<Head />", "<Head nonce={nonce} />");
replace(document, "<NextScript />", "<NextScript nonce={nonce} />");
write(document, read(document) + `
Document.getInitialProps = async (context: DocumentContext) => {
  const props = await NextDocument.getInitialProps(context);
  const nonce = context.req?.headers["x-confuse-nonce"];
  return { ...props, ...(typeof nonce === "string" && { nonce }) };
};
`);

const evals = path.join(src, "pages/project/[projectId]/evals/index.tsx");
adaptEvaluatorPlugins(path.join(src, "features/evals/v2"), { replace, read, write });
replace(
  evals,
  read(evals).split('export { default } from "@/src/features/evals/v2/pages/EvaluatorsPage";')[0],
  "",
);
const gateway = path.join(src, "pages/organization/[organizationId]/ai-gateway/[page].tsx");
replace(gateway, 'import { prisma } from "@langfuse/shared/src/db";\n', "");
replace(gateway, 'import { getGatewaySetupRedirect } from "@/src/features/ai-gateway/server/gatewaySetupRedirect";\n', "");
replace(gateway, 'import { getServerAuthSession } from "@/src/server/auth";\n', "");
replace(gateway, read(gateway).slice(read(gateway).indexOf("  const session = await ")), "  return { props: {} };\n};\n");

const configRedirect = path.join(src, "features/evals/server/getEvalConfigsConfigRedirectPageServerSideProps.ts");
replace(configRedirect, 'import { prisma } from "@langfuse/shared/src/db";\n', "");
removeBetween(configRedirect, "  const evaluator = await ", "  return {\n    redirect:");

const settings = path.join(src, "features/projects/ProjectSettingsPage.tsx");
const deleteProject = path.join(src, "features/projects/components/DeleteProjectDialogController/DeleteProjectDialogController.tsx");
replace(deleteProject, 'import { env } from "@/src/env.mjs";\n', "");
replace(deleteProject, '        window.location.href = env.NEXT_PUBLIC_BASE_PATH ?? "/";',
  '        window.location.href = "/organization/" + (organization?.id ?? "local");');
replace(deleteProject, "      renderDialog={() => {\n", `      renderDialog={() => {
        const protection = deletionProtection.data as { defaultLocalProject?: boolean } | undefined;
        if (protection?.defaultLocalProject) {
          return <Dialog title="Default local project" text="This project holds the workspace configuration." />;
        }
`);
for (const prefix of [
  "import { AuditLogsSettingsPage }",
  "import { useExternalMediaStorage }",
  "import { ExternalMediaStorageIntegrationCard }",
]) {
  const line = read(settings).split("\n").find(value => value.startsWith(prefix));
  if (!line) throw new Error("Missing project settings import " + prefix);
  replace(settings, line + "\n", "");
}
removeBetween(settings, '  {\n    title: "Members",', '  {\n    title: "Exports",');
removeBetween(settings, '  {\n    title: "Audit Logs",', '];\n');
const integrations = read(settings).indexOf("\nconst Integrations = ");
if (integrations === -1) throw new Error("Missing project settings integrations");
write(settings, read(settings).slice(0, integrations) + "\n");
write(settings, 'import { LocalExport } from "@/src/confuse/DesktopControls";\n' + read(settings));
replace(settings, "    content: <BatchExportsSettingsPage projectId={project.id} />,", `    content: (
      <div className="flex flex-col gap-6">
        <LocalExport project={project.id} />
        <BatchExportsSettingsPage projectId={project.id} />
      </div>
    ),`);

const batchExportsSettings = path.join(src, "features/batch-exports/components/BatchExportsSettingsPage.tsx");
removeBetween(batchExportsSettings, '      <p className="mb-4 text-sm">', "      {hasAccess ? (");
const batchExportButton = path.join(src, "components/BatchExportTableButton.tsx");
replace(batchExportButton, "You will receive an email when the export is ready.", "Confuse will notify you when the export is ready.");
const batchExports = path.join(src, "features/batch-exports/components/BatchExportsTable/ConnectedBatchExportsTable.tsx");
write(batchExports, 'import { toast } from "sonner";\nimport { invoke } from "@/src/confuse/native";\n' + read(batchExports));
replace(batchExports, "    page: paginationState.pageIndex,\n  });", `    page: paginationState.pageIndex,
  }, {
    refetchInterval: (query) => query.state.data?.exports?.some(
      (row) => row.status === "QUEUED" || row.status === "PROCESSING",
    ) ? 1500 : false,
    refetchIntervalInBackground: true,
  });`);
replace(batchExports, "            window.location.href = data.url;", `            void invoke("desktop.download-export", { url: data.url }).catch((error) => {
              toast.error("Could not open export", { description: error.message });
            });`);
const datasetBatchStatus = path.join(src, "features/batch-actions/components/AddObservationsToDatasetDialog/StatusStep.tsx");
replace(datasetBatchStatus, "      refetchInterval: 2000, // Poll every 2 seconds",
  `      refetchInterval: ({ state }) => ["COMPLETED", "FAILED", "PARTIAL"].includes(state.data?.status ?? "") ? false : 2000,
      refetchIntervalInBackground: true,`);

const classicSidebar = path.join(src, "components/nav/AppSidebar/AppSidebar.tsx");
replace(classicSidebar, 'import * as React from "react";',
  'import * as React from "react";\nimport { AccountUnreadDot, useAccountMenuLabel, useDesktopControls } from "@/src/confuse/DesktopControls";');
replace(classicSidebar, "  SidebarRail,\n", "  SidebarRail,\n  useSidebar,\n");
replace(classicSidebar, "  const versionDetails = describeVersionState(versionState, version);", `  const collapsed = useSidebar().state === "collapsed" && !isMobile;
  const { onAccountMenuClosed } = useDesktopControls();
  const accountLabel = useAccountMenuLabel(user.name || user.email);
  const versionDetails = describeVersionState(versionState, version);`);
replace(classicSidebar, '              className="data-[state=open]:bg-sidebar-accent data-[state=open]:text-sidebar-accent-foreground"', `              data-confuse-account-menu=""
              aria-label={accountLabel}
              className="relative data-[state=open]:bg-sidebar-accent data-[state=open]:text-sidebar-accent-foreground"`);
replace(classicSidebar, '              <div className="grid flex-1 text-left text-sm leading-tight">\n                <span className="truncate font-bold"', `              {collapsed && <AccountUnreadDot className="end-0.5 top-0.5" />}
              <div className="grid flex-1 text-left text-sm leading-tight">
                <span className="truncate font-bold"`);
replace(classicSidebar, '            side={isMobile ? "bottom" : "right"}', `            onCloseAutoFocus={onAccountMenuClosed}
            side={isMobile ? "bottom" : "right"}`);
const sidebar = path.join(src, "features/app-shell/components/AppShellSidebarPanel.tsx");
const accountButton = path.join(src, "features/app-shell/components/SidebarAccountButton.tsx");
write(accountButton, 'import { AccountUnreadDot, useAccountMenuLabel } from "@/src/confuse/DesktopControls";\n' + read(accountButton));
replace(accountButton, '  const versionDetails = describeVersionState(versionState);', `  const accountLabel = useAccountMenuLabel(user.name || user.email);
  const versionDetails = describeVersionState(versionState);`);
replace(accountButton, '      aria-label={`Account menu for ${user.name || user.email}`}', '      data-confuse-account-menu=""\n      aria-label={accountLabel}');
replace(accountButton, '        {surface === "collapsed" && versionStatusDot && (', `        {surface === "collapsed" && <AccountUnreadDot className="start-0.5 top-0.5" />}
        {surface === "collapsed" && versionStatusDot && (`);
const appShellUserMenu = path.join(src, "features/app-shell/components/SidebarUserMenu.tsx");
write(appShellUserMenu, 'import { useDesktopControls } from "@/src/confuse/DesktopControls";\n' + read(appShellUserMenu));
replace(appShellUserMenu, '  const open = useAppShellSidebar', '  const { onAccountMenuClosed } = useDesktopControls();\n  const open = useAppShellSidebar');
replace(appShellUserMenu, '        onCloseAutoFocus={onCloseAutoFocus}', `        onCloseAutoFocus={(event) => {
          if (!onAccountMenuClosed(event)) onCloseAutoFocus(event);
        }}`);

const authenticatedLayout = path.join(src, "components/layouts/app-layout/variants/AuthenticatedLayout.tsx");
const desktopPathnames = JSON.stringify(desktopPages.map(file => "/" + file.replace(/(?:\/index)?\.tsx$/, "")));
const defaultHead = path.join(src, "components/layouts/default-head/DefaultHead.tsx");
// Desktop pages set their own localized document titles.
replace(defaultHead, "<title>{title}</title>", "{!" + desktopPathnames + ".includes(pathname) && <title>{title}</title>}");
replace(authenticatedLayout, "<title>{metadata.title}</title>",
  "{!" + desktopPathnames + ".includes(router.pathname) && <title>{metadata.title}</title>}");
write(authenticatedLayout, 'import { useDesktopControls } from "@/src/confuse/DesktopControls";\nimport { useDesktopLocale } from "@/src/confuse/DesktopLocale";\nimport { languages } from "@/src/confuse/locale.mjs";\n' + read(authenticatedLayout));
replace(authenticatedLayout, '  const userMenuItems: UserNavigationItem[] = [', `  const { locale, selectLanguage, t } = useDesktopLocale();
  const { unread, requestAccountPanel } = useDesktopControls();
  const userMenuItems: UserNavigationItem[] = [`);
replace(authenticatedLayout, '      name: "Settings",\n      href:', '      name: "Settings",\n      content: t("Settings"),\n      href:');
for (const [label, indent] of [["View mode", 12], ["Feature preview", 12], ["V4 migration", 12]]) {
  replace(authenticatedLayout, `name: "${label}",`, `name: "${label}",\n${" ".repeat(indent)}content: t("${label}"),`);
}
replace(authenticatedLayout, '      content: <ThemeToggle />,\n    },', `      content: <ThemeToggle />,
    },
    {
      type: "radio-submenu",
      name: "Language",
      content: t("Language"),
      value: locale,
      options: languages,
      onValueChange: selectLanguage,
    },
    {
      type: "action",
      name: "Notifications",
      content: (
        <>
          {t("Notifications")}
          {unread > 0 && (
            <span className="text-muted-foreground ml-auto pl-3 tabular-nums" aria-label={t("{count} unread", { count: unread })}>
              {unread}
            </span>
          )}
        </>
      ),
      onClick: () => requestAccountPanel("notifications"),
    },
    {
      type: "action",
      name: "Connect Agents",
      content: t("Connect Agents"),
      onClick: () => requestAccountPanel("setup"),
    },`);
replace(authenticatedLayout, '      onClick: () => {\n        capture("app_shell:variant_switched"', `      content: t(otherShellVariant === "classic" ? "Switch to classic navigation" : "Try the new navigation"),
      onClick: () => {
        capture("app_shell:variant_switched"`);
replace(authenticatedLayout, '{ type: "action" as const, name: "Sign out", onClick: onSignOut }', '{ type: "action" as const, name: "Sign out", content: t("Sign out"), onClick: onSignOut }');

const userMenu = path.join(src, "components/nav/UserMenuItems.tsx");
replace(userMenu, '  DropdownMenuItem,\n', '  DropdownMenuItem,\n  DropdownMenuRadioGroup,\n  DropdownMenuRadioItem,\n');
replace(userMenu, '      subItems: UserNavigationLeafItem[];\n    });', `      subItems: UserNavigationLeafItem[];
    })
  | (UserNavigationItemBase & {
      type: "radio-submenu";
      value: string;
      options: ReadonlyArray<{ label: string; value: string }>;
      onValueChange: (value: string) => void;
    });`);
replace(userMenu, '  if (item.type === "submenu") {', `  if (item.type === "radio-submenu") {
    return (
      <DropdownMenuSub>
        <DropdownMenuSubTrigger>{item.content ?? item.name}</DropdownMenuSubTrigger>
        <DropdownMenuSubContent sideOffset={submenuSideOffset}>
          <DropdownMenuRadioGroup value={item.value} onValueChange={item.onValueChange}>
            {item.options.map((option) => (
              <DropdownMenuRadioItem key={option.value} value={option.value} lang={option.value}>
                {option.label}
              </DropdownMenuRadioItem>
            ))}
          </DropdownMenuRadioGroup>
        </DropdownMenuSubContent>
      </DropdownMenuSub>
    );
  }
  if (item.type === "submenu") {`);

const dropdownMenu = path.join(src, "components/ui/dropdown-menu.tsx");
replace(dropdownMenu, '<span className="size-2 rounded-full bg-current" aria-hidden />',
  '<span className="block size-2 rounded-full bg-current" aria-hidden />');

const designsDialog = path.join(src, "components/design-system/Dialog/Dialog.tsx");
localeHook(designsDialog);
replace(designsDialog, '  closeLabel?: string;', '  closeLabel?: string;\n  onCloseAutoFocus?: (event: Event) => void;');
replace(designsDialog, '  closeLabel,', '  closeLabel,\n  onCloseAutoFocus,');
replace(designsDialog, '  const container = useLayerContainer("modal");', '  const { t } = useDesktopLocale();\n  const container = useLayerContainer("modal");');
replace(designsDialog, '        onOpenAutoFocus={(event)', '        onCloseAutoFocus={onCloseAutoFocus}\n        onOpenAutoFocus={(event)');
replace(designsDialog, '<span className="sr-only">Close</span>', '<span className="sr-only">{t("Close")}</span>');
replace(designsDialog, 'text={closeLabel ?? "Cancel"}', 'text={closeLabel ?? t("Cancel")}');

function localeHook(file) {
  const code = read(file);
  const firstImport = code.indexOf("import ");
  if (firstImport === -1) throw new Error("Missing import in " + path.relative(src, file));
  write(file, code.slice(0, firstImport) + 'import { useDesktopLocale } from "@/src/confuse/DesktopLocale";\n' + code.slice(firstImport));
}

const searchInput = path.join(src, "components/design-system/SearchInput/SearchInput.tsx");
localeHook(searchInput);
replace(searchInput, "    const inputRef = React.useRef<HTMLInputElement>(null);",
  '    const { t } = useDesktopLocale();\n    const inputRef = React.useRef<HTMLInputElement>(null);');
replace(searchInput, 'aria-label="Search"', 'aria-label={t("Search")}');
replace(searchInput, 'aria-label="Clear search"', 'aria-label={t("Clear search")}');
replace(searchInput, '          type="search"', '          type="search"\n          aria-label={placeholder}');

const themeToggle = path.join(src, "features/theming/ThemeToggle.tsx");
localeHook(themeToggle);
replace(themeToggle, 'export function ThemeToggle() {', 'export function ThemeToggle() {\n  const { t } = useDesktopLocale();');
replace(themeToggle, '>Theme</span>', '>{t("Theme")}</span>');
for (const label of ["Light mode", "Dark mode", "System mode"]) {
  replace(themeToggle, `title="${label}"`, `title={t("${label}")}`);
}

const classicNavigation = path.join(src, "components/nav/NavMain.tsx");
localeHook(classicNavigation);
replace(classicNavigation, '  const { state, isMobile } = useSidebar();', '  const { t } = useDesktopLocale();\n  const { state, isMobile } = useSidebar();');
replace(classicNavigation, '              {group}', '              {t(group)}');
replace(classicNavigation, '  if (item.menuNode)', '  const { t } = useDesktopLocale();\n  if (item.menuNode)');
replace(classicNavigation, 'tooltip={item.title}', 'tooltip={t(item.title)}');
replace(classicNavigation, 'function NavItemContent({ item }: { item: NavMainItem }) {', 'function NavItemContent({ item }: { item: NavMainItem }) {\n  const { t } = useDesktopLocale();');
replace(classicNavigation, 'title={item.title}', 'title={t(item.title)}');
replace(classicNavigation, '            {item.title}', '            {t(item.title)}');
replace(classicNavigation, '<span>{item.title}</span>', '<span>{t(item.title)}</span>');

const sidebarNavigation = path.join(src, "features/app-shell/components/SidebarNavigation.tsx");
localeHook(sidebarNavigation);
replace(sidebarNavigation, '  const headingId = useId();', '  const { t } = useDesktopLocale();\n  const headingId = useId();');
replace(sidebarNavigation, '          {title}\n          {ROUTE_GROUP_BADGES', '          {t(title)}\n          {ROUTE_GROUP_BADGES');
replace(sidebarNavigation, '  const { close } = useAppShellSidebarActions();', '  const { t } = useDesktopLocale();\n  const { close } = useAppShellSidebarActions();');
replace(sidebarNavigation, 'aria-label={`${item.title}: ${item.disabledReason}`}', 'aria-label={`${t(item.title)}: ${item.disabledReason}`}');
replace(sidebarNavigation, '              label={item.title}', '              label={t(item.title)}');
replace(sidebarNavigation, '      label={item.title}', '      label={t(item.title)}');

for (const file of ["SidebarExpansionToggle", "SidebarBorderToggle"]) {
  const toggle = path.join(src, `features/app-shell/components/${file}.tsx`);
  localeHook(toggle);
  replace(toggle, '  const label = isExpanded ? "Collapse sidebar" : "Expand sidebar";',
    '  const { t } = useDesktopLocale();\n  const label = t(isExpanded ? "Collapse sidebar" : "Expand sidebar");');
}
const classicToggle = path.join(src, "components/ui/sidebar.tsx");
localeHook(classicToggle);
const classicToggleContent = read(classicToggle).split('  const { toggleSidebar } = useSidebar();');
if (classicToggleContent.length !== 3) throw new Error("Langfuse classic sidebar toggle entries changed");
write(classicToggle, classicToggleContent.join('  const { t } = useDesktopLocale();\n  const { toggleSidebar } = useSidebar();'));
replace(classicToggle, '<span className="sr-only">Toggle Sidebar</span>', '<span className="sr-only">{t("Toggle Sidebar")}</span>');
replace(classicToggle, 'aria-label="Toggle Sidebar"', 'aria-label={t("Toggle Sidebar")}');
replace(classicToggle, 'title="Toggle Sidebar"', 'title={t("Toggle Sidebar")}');

// Mark the static section headings at their definitions so names of saved records stay intact.
const pageHeader = path.join(src, "components/layouts/page-header.tsx");
localeHook(pageHeader);
replace(pageHeader, '  title: string;\n  breadcrumb?', '  title: string;\n  translateTitle?: boolean;\n  breadcrumb?');
replace(pageHeader, '  title,\n  itemType,', '  title,\n  translateTitle,\n  itemType,');
replace(pageHeader, '  const appNavigation = useAppNavigation();', '  const { t } = useDesktopLocale();\n  const appNavigation = useAppNavigation();');
replace(pageHeader, '                    title={title}', '                    title={translateTitle ? t(title) : title}');
const mobileTitle = path.join(src, "components/layouts/MobilePageTitle.tsx");
localeHook(mobileTitle);
replace(mobileTitle, '  const {\n    title,', '  const { t } = useDesktopLocale();\n  const {\n    title: sourceTitle,\n    translateTitle,');
replace(mobileTitle, '  } = headerProps;', '  } = headerProps;\n  const title = translateTitle ? t(sourceTitle) : sourceTitle;');
for (const [file, title] of [
  ["dashboard/ProjectHomePage", "Home"], ["dashboard/DashboardsPage", "Dashboards"],
  ["monitors/pages/ListMonitorsPage", "Alerts"], ["traces/TracesPage", "Tracing"],
  ["tracing-tables/observations/ObservationsPage", "Tracing"], ["sessions/SessionsPage", "Sessions"],
  ["users/UsersPage", "Users"], ["topics/TopicsPage", "Topics"], ["prompts/PromptsPage", "Prompts"],
  ["skills/components/SkillsPage", "Skills"], ["datasets/DatasetsPage", "Datasets"],
  ["experiments/ExperimentsPage", "Experiments"], ["evals/pages/EvaluatorsPage", "Evaluators"],
  ["evals/pages/TemplatesPage", "Evaluators"], ["evals/v2/pages/EvaluatorsPage", "Evaluators"],
  ["scores/ScoresPage", "Scores"], ["scores/ScoresAnalyticsPage", "Scores"],
  ["playground/page/PlaygroundPage", "Playground"], ["settings/SettingsPage", "Settings"],
]) {
  const page = path.join(src, `features/${file}.tsx`);
  const source = read(page);
  const term = `title: "${title}"`;
  if (!source.includes(term)) throw new Error("Missing section heading in " + path.relative(src, page));
  write(page, source.replaceAll(term, `${term}, translateTitle: true`));
}

const promptDetail = path.join(src, "features/prompts/components/PromptDetail.tsx");
localeHook(promptDetail);
replace(promptDetail, '  const projectId = useProjectIdFromURL();', '  const { t } = useDesktopLocale();\n  const projectId = useProjectIdFromURL();');
replace(promptDetail, `  const promptHistory = api.prompts.allVersions.useQuery(promptHistoryInput, {
    enabled: Boolean(projectId),
  });
  const prompt = currentPromptVersion`, `  const recapPromptId = router.query.recapPromptId;
  const promptHistory = api.prompts.allVersions.useQuery(promptHistoryInput, {
    enabled: Boolean(projectId),
    ...(recapPromptId !== undefined && { refetchOnMount: "always" as const }),
  });
  const prompt = recapPromptId !== undefined
    ? promptHistory.data?.promptVersions.find((version) => version.id === recapPromptId)
    : currentPromptVersion`);
replace(promptDetail, '  if (!promptHistory.data || !prompt) {', `  if (recapPromptId !== undefined && promptHistory.isSuccess && !promptHistory.isFetching && !prompt) {
    return <Page headerProps={{ title: t("Prompts") }}>
      <p role="status" className="p-3 text-sm text-muted-foreground">{t("Saved Prompt version was deleted.")}</p>
    </Page>;
  }
  if (!promptHistory.data || !prompt || (recapPromptId !== undefined && promptHistory.isFetching)) {`);
replace(promptDetail, '                  setCurrentPromptVersion(version);\n                  setCurrentPromptLabel(null);', `                  if (recapPromptId !== undefined && version !== prompt.version) {
                    const { recapPromptId: _recapPromptId, label: _label, ...query } = router.query;
                    void router.replace({ pathname: router.pathname, query: { ...query, version } }, undefined, { shallow: true });
                  } else {
                    setCurrentPromptVersion(version);
                    setCurrentPromptLabel(null);
                  }`);

const accountSettings = path.join(src, "features/account/AccountSettingsPage.tsx");
localeHook(accountSettings);
removeBetween(accountSettings, 'import {\n  Dialog,\n', 'import { useSession }');
for (const importName of ["SettingsDangerZone", "Link", "showErrorToast", "signOutCleanly", "ConfirmationDialogController", "classifyTrpcToastError"]) {
  const line = read(accountSettings).split("\n").find(line => line.startsWith(`import { ${importName} }`) || line.startsWith(`import ${importName} from`));
  if (!line) throw new Error("Missing upstream account import " + importName);
  replace(accountSettings, line + "\n", "");
}
replace(accountSettings, 'import { api, reportNonTrpcError }', 'import { api }');
removeBetween(accountSettings, 'function DeleteAccountButton()', 'type AccountSettingsPage');
removeBetween(accountSettings, 'export function useAccountSettingsPages()', '  {\n    title: "General",');
replace(accountSettings, '  {\n    title: "General",', 'export function useAccountSettingsPages(): AccountSettingsPage[] {\n  return [{\n    title: "General",');
removeBetween(accountSettings, '    content: (\n', '  },\n];');
replace(accountSettings, '  },\n];', '    content: <UpdateDisplayName />,\n  }];\n}');
replace(accountSettings, 'function UpdateDisplayName() {', 'function UpdateDisplayName() {\n  const { t } = useDesktopLocale();');
replace(accountSettings, 'title: "Display Name Updated",', 'title: t("Display Name Updated"),');
replace(accountSettings, 'description: "Your display name has been successfully updated.",', 'description: t("Your display name has been successfully updated."),');
replace(accountSettings, '<Header title="Display Name" />', '<Header title={t("Display Name")} />');
replace(accountSettings, '              Save\n', '              {t("Save")}\n');
removeBetween(accountSettings, '        {form.getValues().name !== "" ? (', '        <Form {...form}>');
replace(accountSettings, '  const updateDisplayName =', '  const name = form.watch("name");\n  const updateDisplayName =');
replace(accountSettings, 'disabled={form.getValues().name === ""}', 'disabled={!name.trim()}');
const settingsPage = path.join(src, "features/settings/SettingsPage.tsx");
replace(settingsPage, 'import { useOrganizationSettingsPages } from "@/src/features/organizations/OrganizationSettingsPage";\n', '');
replace(settingsPage, '  const organizationPages = useOrganizationSettingsPages();\n', '');
replace(settingsPage, '    organizationPages,\n  });', '    organizationPages: [],\n  });');

const pageTabs = path.join(src, "components/layouts/PageTabs.tsx");
localeHook(pageTabs);
replace(pageTabs, '  const router = useRouter();', '  const { t } = useDesktopLocale();\n  const router = useRouter();');
replace(pageTabs, 'label={tab.label}', 'label={t(tab.label)}');

const home = path.join(src, "features/dashboard/ProjectHomePage.tsx");
localeHook(home);
replace(home, 'function HomeDashboard({ readPath }: { readPath: ResolvedReadPath }) {', 'function HomeDashboard({ readPath }: { readPath: ResolvedReadPath }) {\n  const { t } = useDesktopLocale();');
replace(home, 'displayedDashboard?.name ?? "Langfuse Home"', 'displayedDashboard?.name ?? t("Langfuse Home")');
replace(home, 'title="Edit this dashboard in Dashboards"', 'title={t("Edit this dashboard in Dashboards")}');
replace(home, '                    Edit this dashboard in Dashboards', '                    {t("Edit this dashboard in Dashboards")}');
replace(home, '<Button>Configure Tracing</Button>', '<Button>{t("Configure Tracing")}</Button>');
replace(home, '                    Configure Tracing\n', '                    {t("Configure Tracing")}\n');
replace(home, 'label="Env"', 'label={t("Env")}');
replace(home, 'label="Environment"', 'label={t("Environment")}');
for (const [card, signature, title, tabs = []] of [
  ["TracesBarListCard", "}) => {", "Traces"],
  ["ScoresCard", "}) {", "Scores"],
  ["ModelCostTableCard", "}) => {", "Model costs"],
  ["UserConsumptionCard", "}) => {", "User consumption", ["Token cost", "Count of Traces"]],
  ["ModelUsageCard", "}) => {", "Model Usage", ["Cost by model", "Cost by type", "Usage by model", "Usage by type"]],
]) {
  const file = path.join(src, `features/dashboard/components/${card}.tsx`);
  localeHook(file);
  replace(file, `\n${signature}\n`, `\n${signature}\n  const { t } = useDesktopLocale();\n`);
  replace(file, `title="${title}"`, `title={t("${title}")}`);
  for (const tab of tabs) replace(file, `tabTitle: "${tab}"`, `tabTitle: t("${tab}")`);
}
const historyCard = path.join(src, "features/dashboard/components/TracesAndObservationsTimeSeriesCard.tsx");
localeHook(historyCard);
replace(historyCard, '\n}) => {\n', '\n}) => {\n  const { t } = useDesktopLocale();\n');
replace(historyCard, 'title={isV2 ? "Observations by time" : "Traces by time"}', 'title={t(isV2 ? "Observations by time" : "Traces by time")}');
replace(historyCard, 'tabTitle: "Traces"', 'tabTitle: t("Traces")');
write(historyCard, read(historyCard).replaceAll('tabTitle: "Observations by Level"', 'tabTitle: t("Observations by Level")'));
const chartStatus = path.join(src, "components/design-system/charts/internal/VisualizationFrame/VisualizationFrame.tsx");
localeHook(chartStatus);
replace(chartStatus, '  const layout = content.type === "error"', '  const { t } = useDesktopLocale();\n  const layout = content.type === "error"');
replace(chartStatus, 'return "Query needs attention";', 'return t("Query needs attention");');
replace(chartStatus, 'content.message ?? "No data"', 'content.message ?? t("No data")');
replace(chartStatus, '{ label: "Retry",', '{ label: t("Retry"),');
replace(chartStatus, '              Read docs', '              {t("Read docs")}');
replace(chartStatus, '                {description}', '                {content.type === "empty" && typeof description === "string" ? t(description) : description}');

const pagedSettings = path.join(src, "components/PagedSettingsContainer.tsx");
localeHook(pagedSettings);
replace(pagedSettings, '  const router = useRouter();', '  const { t } = useDesktopLocale();\n  const router = useRouter();');
replace(pagedSettings, 'placeholder="Select a page"', 'placeholder={t("Select a page")}');
replace(pagedSettings, '                      {page.title}', '                      {t(page.title)}');
replace(pagedSettings, 'title={page.title}', 'title={t(page.title)}');
replace(pagedSettings, '  if ("href" in page) {\n    return (\n      <Link', '  const { t } = useDesktopLocale();\n  if ("href" in page) {\n    return (\n      <Link');
write(pagedSettings, read(pagedSettings).replaceAll('{page.title}', '{t(page.title)}').replaceAll('{group.section}', '{t(group.section)}'));

const dataTable = path.join(src, "components/table/data-table.tsx");
localeHook(dataTable);
replace(dataTable, '}: TableBodyComponentProps<TData>) {', '}: TableBodyComponentProps<TData>) {\n  const { t } = useDesktopLocale();');
replace(dataTable, 'No results.{" "}', '{t("No results.")}{" "}');
const filterToggle = path.join(src, "components/table/FilterToggleButton.tsx");
localeHook(filterToggle);
replace(filterToggle, '  const { open, setOpen } = useDataTableControls();', '  const { t } = useDesktopLocale();\n  const { open, setOpen } = useDataTableControls();');
replace(filterToggle, '<span>Filters</span>', '<span>{t("Filters")}</span>');
const refreshButton = path.join(src, "components/table/DataTableRefreshButton.tsx");
localeHook(refreshButton);
replace(refreshButton, '  const activeInterval =', '  const { t } = useDesktopLocale();\n  const activeInterval =');
replace(refreshButton, 'title="Refresh"', 'title={t("Refresh")}');
replace(refreshButton, 'activeInterval?.label ?? "Off"', 'activeInterval?.label === "Off" || !activeInterval ? t("Off") : activeInterval.label');
replace(refreshButton, '? "Auto-refresh off"\n                    : `Every ${option.label}`', '? t("Auto-refresh off")\n                    : t("Every {interval}", { interval: option.label })');

const navigationFilters = path.join(src, "components/layouts/app-layout/utils/navigationFilters.ts");
replace(navigationFilters, "      ctx.uiCustomization &&\n", "      ctx.uiCustomization?.visibleModules &&\n");
const navigationRoutes = path.join(src, "components/layouts/routes.tsx");
replace(navigationRoutes, "  BellRing,\n  Database,", "  BellRing,\n  Compass,\n  Database,\n  FlaskConical,\n  Layers,");
replace(navigationRoutes, '  {\n    title: "Topics",', `  {
    title: "Recap",
    href: "/project/[projectId]/recap",
    isActive: matchesPathname(["/project/[projectId]/recap"]),
    icon: Layers,
    group: RouteGroup.Observability,
    section: RouteSection.Main,
  },
  {
    title: "Topics",`);
replace(navigationRoutes, '  {\n    title: "Experiments",', `  {
    title: "Benchmark Discovery",
    href: "/project/[projectId]/benchmarks",
    isActive: matchesPathname(["/project/[projectId]/benchmarks"]),
    icon: Compass,
    group: RouteGroup.Evaluation,
    section: RouteSection.Main,
  },
  {
    title: "Harbor",
    href: "/project/[projectId]/harbor",
    isActive: matchesPathname(["/project/[projectId]/harbor"]),
    icon: FlaskConical,
    group: RouteGroup.Evaluation,
    section: RouteSection.Main,
  },
  {
    title: "Experiments",`);
for (const [file, fragment] of [
  [classicSidebar, '  const activeNotifications = !v4UpgradeUiEnabled\n    ? getActiveSidebarNotifications(notificationState.dismissedIds)\n    : [];'],
  [sidebar, '  const activeNotifications = v4UpgradeUiEnabled\n    ? []\n    : getActiveSidebarNotifications(notificationState.dismissedIds);'],
]) replace(file, fragment, "  const activeNotifications: ReturnType<typeof getActiveSidebarNotifications> = [];");

const playgroundProvider = path.join(src, "features/playground/page/context/PlaygroundProvider.tsx");
replace(playgroundProvider, "  const [isStreaming, setIsStreaming] = useState(false);", `  const [isStreaming, setIsStreaming] = useState(false);
  const activeCompletion = useRef<AbortController | null>(null);
  useEffect(() => () => activeCompletion.current?.abort(), [projectId]);`);
replace(playgroundProvider, "    async (streaming = true) => {\n      try {", `    async (streaming = true) => {
      if (activeCompletion.current) {
        activeCompletion.current.abort();
        return;
      }
      const controller = new AbortController();
      activeCompletion.current = controller;
      const desktopRequest = { signal: controller.signal, sourcePrompt };
      try {`);
for (const fragment of [
  "            tools,\n            streaming,",
  "            structuredOutputSchema,\n            streaming,",
  "            const completionStream = getChatCompletionStream(\n              projectId,\n              finalMessages,\n              modelParams,",
  "            const result = await getChatCompletionNonStreaming(\n              projectId,\n              finalMessages,\n              modelParams,",
]) {
  replace(playgroundProvider, fragment, fragment + (fragment.startsWith("            const") ? "\n              desktopRequest," : "\n            desktopRequest,"));
}
replace(playgroundProvider, '      } catch (err) {\n        const errorMessage =', '      } catch (err) {\n        if (controller.signal.aborted) return;\n        const errorMessage =');
replace(playgroundProvider, '      } finally {\n        setIsStreaming(false);', '      } finally {\n        activeCompletion.current = null;\n        setIsStreaming(false);');
let calls = read(playgroundProvider);
const origin = calls.indexOf("async function getChatCompletionWithTools(");
if (origin === -1) throw new Error("Missing upstream Playground completion helper");
const helpers = calls.slice(origin)
  .replaceAll("  streaming = false,\n", "  streaming: boolean,\n  desktopRequest: DesktopCompletionRequest,\n")
  .replaceAll("  modelParams: UIModelParams,\n) {", "  modelParams: UIModelParams,\n  desktopRequest: DesktopCompletionRequest,\n) {")
  .replace("  modelParams: UIModelParams,\n): Promise<{ content: string;", "  modelParams: UIModelParams,\n  desktopRequest: DesktopCompletionRequest,\n): Promise<{ content: string;")
  .replaceAll("    modelParams: getFinalModelParams(modelParams),", "    modelParams: getFinalModelParams(modelParams),\n    sourcePrompt: desktopRequest.sourcePrompt,")
  .replaceAll('method: "POST",\n      headers:', 'method: "POST",\n      signal: desktopRequest.signal,\n      headers:')
  .replace("const token = decoder.decode(value);", "const token = decoder.decode(value, { stream: true });")
  .replace("      yield token;\n    }", "      yield token;\n    }\n    const tail = decoder.decode();\n    if (tail) yield tail;");
write(playgroundProvider, calls.slice(0, origin) + "type DesktopCompletionRequest = { signal: AbortSignal; sourcePrompt: PlaygroundSourcePrompt | null };\n\n" + helpers);
const submitButton = path.join(src, "features/playground/page/components/Messages.tsx");
replace(submitButton, "        loading={isStreaming}\n", "");
replace(submitButton, "<p>Submit</p>", '<p>{isStreaming ? "Stop" : "Submit"}</p>');

const monitorForm = path.join(src, "features/monitors/components/MonitorForm.tsx");
replace(monitorForm,
  "<FormDescription>\n                        Send Alerts to Slack, Webhooks, and GitHub Actions.\n                      </FormDescription>",
  "");
const monitorAutomations = path.join(src, "features/monitors/components/MonitorAutomationsPanel.tsx");
replace(monitorAutomations, "  Check,\n", "  Bell,\n  Check,\n");
replace(monitorAutomations, "Set up Slack, Webhook, and Github Action Automations to Receive\n              Alerts", "Loading notification destinations…");
removeBetween(monitorAutomations, "          {/* One CTA for both states:", "        </CardContent>");
replace(monitorAutomations, "<ActionIcon type={automation.action.type as ActionTypes} />", '<Bell size="base" />');
const monitorAutomationSource = read(monitorAutomations);
write(monitorAutomations, monitorAutomationSource.slice(0, monitorAutomationSource.indexOf("/**\n * AddAutomationDropdown")));

const submenu = path.join(src, "components/design-system/ControlledDropdownMenu/ControlledDropdownMenu.tsx");
replace(submenu, "delay: { open: 75, close: 100 },", "delay: { open: 150, close: 300 },");

const prismaSchema = read(path.join(shared, "prisma/schema.prisma"));
const enums = Array.from(prismaSchema.matchAll(/^enum (\w+) \{\n([^}]+)^\}/gm), ([, name, body]) => {
  const variants = Array.from(body.matchAll(/^\s*([A-Z_a-z]\w*)\s*(?:@[^\n]+|\/\/[^\n]*)?$/gm), match => match[1]);
  return "export const " + name + " = " + JSON.stringify(Object.fromEntries(variants.map(variant => [variant, variant]))) + " as const;";
});
if (enums.length === 0) throw new Error("Upstream enum declarations missing");
write(path.join(shared, "src/db.ts"), enums.join("\n") + "\nexport { default as Decimal } from 'decimal.js';\n");

const aliases = {};
for (const [name, spec] of Object.entries(json(path.join(shared, "package.json")).exports)) {
  if (!spec?.import?.startsWith("./dist/src/")) continue;
  const destination = path.join(shared, spec.import.replace("./dist/src/", "src/").replace(/\.js$/, ""));
  aliases["@langfuse/shared" + name.slice(1) + "$"] = destination;
}
aliases["@prisma/client$"] = path.join(shared, "src/db.ts");
aliases["@repo/langfuse-skills$"] = path.join(workspace, "packages/langfuse-skills/src/index.js");
for (const entry of ["index", "si", "brand", "tb"]) {
  aliases["@langfuse/icons" + (entry === "index" ? "" : "/" + entry) + "$"] = path.join(icons, "dist", entry + ".js");
}
const adapterAliases = path.join(root, "aliases.json");
if (existsSync(adapterAliases)) {
  for (const [name, file] of Object.entries(json(adapterAliases))) aliases[name + "$"] = path.join(src, "confuse", file);
}
const relativeAliases = Object.fromEntries(Object.entries(aliases).map(([name, target]) => [
  name.slice(0, -1), "./" + path.relative(web, target),
]));
write(path.join(web, "confuse-aliases.json"), JSON.stringify(relativeAliases, null, 2));

if (!existsSync(path.join(workspace, "node_modules"))) symlinkSync(dependencies, path.join(workspace, "node_modules"), "dir");
await build({
  entryPoints: [path.join(icons, "src/create-icon.tsx"), path.join(icons, "src/brand.tsx")],
  outdir: path.join(icons, "dist"), format: "esm", jsx: "automatic",
});
execFileSync(process.execPath, [path.join(icons, "scripts/generate.cjs")], { stdio: "inherit" });

const catalog = json(path.join(web, "confuse-upstream.json"));
const sha = await import("node:crypto").then(({ createHash }) => filename => createHash("sha256").update(readFileSync(filename)).digest("hex"));
catalog.desktopEntries = Object.fromEntries(desktopPages.map(file => [file, sha(path.join(src, "pages", file))]));
catalog.benchmarkSources = Object.fromEntries(benchmarkCatalog.entries.map(({ id, sources }) => [id, sources.map(({ url }) => url)]));
catalog.localAdaptations = Object.fromEntries(Object.entries(catalog.entries).flatMap(([file, original]) => {
  const staged = sha(path.join(web, "src/pages", file));
  return original === staged ? [] : [[file, staged]];
}));
catalog.access = Object.fromEntries(["project", "organization"].map(scope => {
  const rights = read(path.join(shared, "src/features/rbac", scope + "AccessRights.ts"));
  const list = rights.match(new RegExp("export const " + scope + "Scopes = \\[([^\\]]+)\\]"));
  if (!list) throw new Error("Invalid upstream " + scope + " access vocabulary");
  return [scope, Array.from(list[1].matchAll(/^\s*"([^"]+)",/gm), match => match[1])];
}));
write(path.join(web, "confuse-upstream.json"), JSON.stringify(catalog, null, 2) + "\n");

if (!process.argv.includes("--stage")) {
  const cleanEnv = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith("NEXT_PUBLIC_")));
  execFileSync(process.execPath, [path.join(dependencies, "next/dist/bin/next"), "build"], {
    cwd: web,
    env: { ...cleanEnv, NEXT_TELEMETRY_DISABLED: "1", NEXT_PUBLIC_BUILD_ID: "confuse-" + catalog.tag },
    stdio: "inherit",
  });
  const dist = path.join(web, ".next");
  const standalone = path.join(dist, "standalone");
  const runtime = path.join(standalone, path.relative(root, web));
  cpSync(path.join(web, "confuse-upstream.json"), path.join(runtime, "confuse-upstream.json"));
  cpSync(path.join(web, "public"), path.join(runtime, "public"), { recursive: true });
  cpSync(path.join(dist, "static"), path.join(runtime, ".next", "static"), { recursive: true });
  cpSync(path.join(workspace, "LICENSE"), path.join(standalone, "LICENSE"));
  await bundleTranscript(path.join(src, "features/events/server/loadTraceTranscript.ts"), shared,
    path.join(standalone, "confuse-transcript.cjs"));
  for (const script of ["render-server.cjs", "paths.cjs"]) {
    cpSync(path.join(root, script), path.join(standalone, script));
  }
}
