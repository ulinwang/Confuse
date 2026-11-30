export function adapt({ localeHook, markStaticTitle, replace, replaceAll }) {
  const home = "features/dashboard/ProjectHomePage.tsx";
  localeHook(home);
  markStaticTitle(home, "Home");
  replace(home, 'function HomeDashboard({ readPath }: { readPath: ResolvedReadPath }) {', 'function HomeDashboard({ readPath }: { readPath: ResolvedReadPath }) {\n  const { t } = useDesktopLocale("home");');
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
    const file = `features/dashboard/components/${card}.tsx`;
    localeHook(file);
    replace(file, `\n${signature}\n`, `\n${signature}\n  const { t } = useDesktopLocale("home");\n`);
    replace(file, `title="${title}"`, `title={t("${title}")}`);
    for (const tab of tabs) replace(file, `tabTitle: "${tab}"`, `tabTitle: t("${tab}")`);
  }

  const historyCard = "features/dashboard/components/TracesAndObservationsTimeSeriesCard.tsx";
  localeHook(historyCard);
  replace(historyCard, '\n}) => {\n', '\n}) => {\n  const { t } = useDesktopLocale("home");\n');
  replace(historyCard, 'title={isV2 ? "Observations by time" : "Traces by time"}', 'title={t(isV2 ? "Observations by time" : "Traces by time")}');
  replace(historyCard, 'tabTitle: "Traces"', 'tabTitle: t("Traces")');
  replaceAll(historyCard, 'tabTitle: "Observations by Level"', 'tabTitle: t("Observations by Level")');
}
