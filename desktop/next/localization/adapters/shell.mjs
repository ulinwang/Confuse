export function adapt({ localeHook, prependImport, replace, replaceAll }) {
  const authenticatedLayout = "components/layouts/app-layout/variants/AuthenticatedLayout.tsx";
  localeHook(authenticatedLayout);
  prependImport(authenticatedLayout, 'import { languages } from "@/src/confuse/locale.mjs";');
  replace(authenticatedLayout, '  const userMenuItems: UserNavigationItem[] = [', '  const { locale, selectLanguage, t } = useDesktopLocale();\n  const userMenuItems: UserNavigationItem[] = [');
  replace(authenticatedLayout, '      name: "Settings",\n      href:', '      name: "Settings",\n      content: t("Settings"),\n      href:');
  for (const [label, indent] of [["View mode", 12], ["Feature preview", 12], ["V4 migration", 12]]) {
    replace(authenticatedLayout, `name: "${label}",`, `name: "${label}",\n${" ".repeat(indent)}content: t("${label}"),`);
  }
  replace(authenticatedLayout, '      onClick: () => {\n        capture("app_shell:variant_switched"', '      content: t(otherShellVariant === "classic" ? "Switch to classic navigation" : "Try the new navigation"),\n      onClick: () => {\n        capture("app_shell:variant_switched"');
  replace(authenticatedLayout, '{ type: "action" as const, name: "Sign out", onClick: onSignOut }', '{ type: "action" as const, name: "Sign out", content: t("Sign out"), onClick: onSignOut }');

  const themeToggle = "features/theming/ThemeToggle.tsx";
  localeHook(themeToggle);
  replace(themeToggle, 'export function ThemeToggle() {', 'export function ThemeToggle() {\n  const { t } = useDesktopLocale();');
  replace(themeToggle, '>Theme</span>', '>{t("Theme")}</span>');
  for (const label of ["Light mode", "Dark mode", "System mode"]) {
    replace(themeToggle, `title="${label}"`, `title={t("${label}")}`);
  }

  const classicNavigation = "components/nav/NavMain.tsx";
  localeHook(classicNavigation);
  replace(classicNavigation, '  const { state, isMobile } = useSidebar();', '  const { t } = useDesktopLocale();\n  const { state, isMobile } = useSidebar();');
  replace(classicNavigation, '              {group}', '              {t(group)}');
  replace(classicNavigation, '  if (item.menuNode)', '  const { t } = useDesktopLocale();\n  if (item.menuNode)');
  replace(classicNavigation, 'tooltip={item.title}', 'tooltip={t(item.title)}');
  replace(classicNavigation, 'function NavItemContent({ item }: { item: NavMainItem }) {', 'function NavItemContent({ item }: { item: NavMainItem }) {\n  const { t } = useDesktopLocale();');
  replace(classicNavigation, 'title={item.title}', 'title={t(item.title)}');
  replace(classicNavigation, '            {item.title}', '            {t(item.title)}');
  replace(classicNavigation, '<span>{item.title}</span>', '<span>{t(item.title)}</span>');

  const sidebarNavigation = "features/app-shell/components/SidebarNavigation.tsx";
  localeHook(sidebarNavigation);
  replace(sidebarNavigation, '  const headingId = useId();', '  const { t } = useDesktopLocale();\n  const headingId = useId();');
  replace(sidebarNavigation, '          {title}\n          {ROUTE_GROUP_BADGES', '          {t(title)}\n          {ROUTE_GROUP_BADGES');
  replace(sidebarNavigation, '  const { close } = useAppShellSidebarActions();', '  const { t } = useDesktopLocale();\n  const { close } = useAppShellSidebarActions();');
  replace(sidebarNavigation, 'aria-label={`${item.title}: ${item.disabledReason}`}', 'aria-label={`${t(item.title)}: ${item.disabledReason}`}');
  replace(sidebarNavigation, '              label={item.title}', '              label={t(item.title)}');
  replace(sidebarNavigation, '      label={item.title}', '      label={t(item.title)}');

  for (const file of ["SidebarExpansionToggle", "SidebarBorderToggle"]) {
    const toggle = `features/app-shell/components/${file}.tsx`;
    localeHook(toggle);
    replace(toggle, '  const label = isExpanded ? "Collapse sidebar" : "Expand sidebar";', '  const { t } = useDesktopLocale();\n  const label = t(isExpanded ? "Collapse sidebar" : "Expand sidebar");');
  }

  const classicToggle = "components/ui/sidebar.tsx";
  localeHook(classicToggle);
  replaceAll(classicToggle, '  const { toggleSidebar } = useSidebar();', '  const { t } = useDesktopLocale("shell");\n  const { toggleSidebar } = useSidebar();', 2);
  replace(classicToggle, '<span className="sr-only">Toggle Sidebar</span>', '<span className="sr-only">{t("Toggle Sidebar")}</span>');
  replace(classicToggle, 'aria-label="Toggle Sidebar"', 'aria-label={t("Toggle Sidebar")}');
  replace(classicToggle, 'title="Toggle Sidebar"', 'title={t("Toggle Sidebar")}');
}
