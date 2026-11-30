export function adapt({ localeHook, markStaticTitle, replace }) {
  markStaticTitle("features/monitors/pages/ListMonitorsPage.tsx", "Alerts");
  const panel = "features/monitors/components/MonitorAutomationsPanel.tsx";
  localeHook(panel);
  replace(panel, '  const utils = api.useUtils();', '  const { t } = useDesktopLocale("alerts");\n  const utils = api.useUtils();');
  replace(panel, '              Loading notification destinations…', '              {t("Loading notification destinations…")}');
}
