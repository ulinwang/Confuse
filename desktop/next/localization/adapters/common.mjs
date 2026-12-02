export function adapt({ localeHook, replace, replaceAll }) {
  const searchInput = "components/design-system/SearchInput/SearchInput.tsx";
  localeHook(searchInput);
  replace(searchInput, "    const inputRef = React.useRef<HTMLInputElement>(null);", '    const { t } = useDesktopLocale("common");\n    const inputRef = React.useRef<HTMLInputElement>(null);');
  replace(searchInput, 'aria-label="Search"', 'aria-label={t("Search")}');
  replace(searchInput, 'aria-label="Clear search"', 'aria-label={t("Clear search")}');
  replace(searchInput, '          type="search"', '          type="search"\n          aria-label={placeholder}');

  const dialog = "components/design-system/Dialog/Dialog.tsx";
  localeHook(dialog);
  replace(dialog, '  const container = useLayerContainer("modal");', '  const { t } = useDesktopLocale();\n  const container = useLayerContainer("modal");');
  replace(dialog, '<span className="sr-only">Close</span>', '<span className="sr-only">{t("Close")}</span>');
  replace(dialog, 'text={closeLabel ?? "Cancel"}', 'text={closeLabel ?? t("Cancel")}');

  const pageHeader = "components/layouts/page-header.tsx";
  localeHook(pageHeader);
  replace(pageHeader, '  title: string;\n  breadcrumb?', '  title: string;\n  translateTitle?: boolean;\n  translationDomain?: string;\n  breadcrumb?');
  replace(pageHeader, '  title,\n  itemType,', '  title,\n  translateTitle,\n  translationDomain,\n  itemType,');
  replace(pageHeader, '  const appNavigation = useAppNavigation();', '  const { t } = useDesktopLocale(translationDomain);\n  const appNavigation = useAppNavigation();');
  replace(pageHeader, '                    title={title}', '                    title={translateTitle ? t(title) : title}');

  const mobileTitle = "components/layouts/MobilePageTitle.tsx";
  localeHook(mobileTitle);
  replace(mobileTitle, '  const {\n    title,', '  const {\n    title: sourceTitle,\n    translateTitle,\n    translationDomain,');
  replace(mobileTitle, '  } = headerProps;', '  } = headerProps;\n  const { t } = useDesktopLocale(translationDomain);');
  replace(mobileTitle, '  } = headerProps;', '  } = headerProps;\n  const title = translateTitle ? t(sourceTitle) : sourceTitle;');

  const pageTabs = "components/layouts/PageTabs.tsx";
  localeHook(pageTabs);
  replace(pageTabs, '  const router = useRouter();', '  const { t } = useDesktopLocale();\n  const router = useRouter();');
  replace(pageTabs, 'label={tab.label}', 'label={t(tab.label)}');

  const chartStatus = "components/design-system/charts/internal/VisualizationFrame/VisualizationFrame.tsx";
  localeHook(chartStatus);
  replace(chartStatus, '  const layout = content.type === "error"', '  const { t } = useDesktopLocale();\n  const layout = content.type === "error"');
  replace(chartStatus, 'return "Query needs attention";', 'return t("Query needs attention");');
  replace(chartStatus, 'content.message ?? "No data"', 'content.message ?? t("No data")');
  replace(chartStatus, '{ label: "Retry",', '{ label: t("Retry"),');
  replace(chartStatus, '              Read docs', '              {t("Read docs")}');
  replace(chartStatus, '                {description}', '                {content.type === "empty" && typeof description === "string" ? t(description) : description}');

  const pagedSettings = "components/PagedSettingsContainer.tsx";
  localeHook(pagedSettings);
  replace(pagedSettings, '  const router = useRouter();', '  const { t } = useDesktopLocale();\n  const router = useRouter();');
  replace(pagedSettings, 'placeholder="Select a page"', 'placeholder={t("Select a page")}');
  replace(pagedSettings, '                      {page.title}', '                      {t(page.title)}');
  replace(pagedSettings, 'title={page.title}', 'title={t(page.title)}');
  replace(pagedSettings, '  if ("href" in page) {\n    return (\n      <Link', '  const { t } = useDesktopLocale();\n  if ("href" in page) {\n    return (\n      <Link');
  replaceAll(pagedSettings, '{page.title}', '{t(page.title)}');
  replaceAll(pagedSettings, '{group.section}', '{t(group.section)}');

  const dataTable = "components/table/data-table.tsx";
  localeHook(dataTable);
  replace(dataTable, '}: TableBodyComponentProps<TData>) {', '}: TableBodyComponentProps<TData>) {\n  const { t } = useDesktopLocale();');
  replace(dataTable, 'No results.{" "}', '{t("No results.")}{" "}');

  const filterToggle = "components/table/FilterToggleButton.tsx";
  localeHook(filterToggle);
  replace(filterToggle, '  const { open, setOpen } = useDataTableControls();', '  const { t } = useDesktopLocale();\n  const { open, setOpen } = useDataTableControls();');
  replace(filterToggle, '<span>Filters</span>', '<span>{t("Filters")}</span>');

  const refreshButton = "components/table/DataTableRefreshButton.tsx";
  localeHook(refreshButton);
  replace(refreshButton, '  const activeInterval =', '  const { t } = useDesktopLocale();\n  const activeInterval =');
  replace(refreshButton, 'title="Refresh"', 'title={t("Refresh")}');
  replace(refreshButton, 'activeInterval?.label ?? "Off"', 'activeInterval?.label === "Off" || !activeInterval ? t("Off") : activeInterval.label');
  replace(refreshButton, '? "Auto-refresh off"\n                    : `Every ${option.label}`', '? t("Auto-refresh off")\n                    : t("Every {interval}", { interval: option.label })', { allowSourceKeys: ["Every {interval}"] });
}
