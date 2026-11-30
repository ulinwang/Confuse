export const coverage = {
  pending: true,
  status: "foundation-partial",
  notes: "Existing shared controls migrated; full table, filter, pagination, export, dialog, rich-text and state coverage remains pending.",
  dynamicKeys: [
    { domain: "common", expression: "title", keys: ["Home", "Dashboards", "Alerts", "Tracing", "Sessions", "Users", "Topics", "Prompts", "Skills", "Datasets", "Experiments", "Evaluators", "Scores", "Playground", "Settings"] },
    { domain: "common", expression: "sourceTitle", keys: ["Home", "Dashboards", "Alerts", "Tracing", "Sessions", "Users", "Topics", "Prompts", "Skills", "Datasets", "Experiments", "Evaluators", "Scores", "Playground", "Settings"] },
    { domain: "common", expression: "tab.label", catalogs: "legacy" },
    { domain: "common", expression: "page.title", catalogs: "legacy" },
    { domain: "common", expression: "group.section", catalogs: "legacy" },
  ],
};
