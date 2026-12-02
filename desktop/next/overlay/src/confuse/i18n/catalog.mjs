import annotation from "./catalogs/zh-CN/annotation.json" with { type: "json" };
import alerts from "./catalogs/zh-CN/alerts.json" with { type: "json" };
import benchmarks from "./catalogs/zh-CN/benchmarks.json" with { type: "json" };
import common from "./catalogs/zh-CN/common.json" with { type: "json" };
import dashboardsWidgets from "./catalogs/zh-CN/dashboards-widgets.json" with { type: "json" };
import datasets from "./catalogs/zh-CN/datasets.json" with { type: "json" };
import evaluators from "./catalogs/zh-CN/evaluators.json" with { type: "json" };
import experiments from "./catalogs/zh-CN/experiments.json" with { type: "json" };
import gateway from "./catalogs/zh-CN/gateway.json" with { type: "json" };
import home from "./catalogs/zh-CN/home.json" with { type: "json" };
import observability from "./catalogs/zh-CN/observability.json" with { type: "json" };
import playground from "./catalogs/zh-CN/playground.json" with { type: "json" };
import prompts from "./catalogs/zh-CN/prompts.json" with { type: "json" };
import scores from "./catalogs/zh-CN/scores.json" with { type: "json" };
import settingsAccount from "./catalogs/zh-CN/settings-account.json" with { type: "json" };
import shell from "./catalogs/zh-CN/shell.json" with { type: "json" };
import skills from "./catalogs/zh-CN/skills.json" with { type: "json" };
import topics from "./catalogs/zh-CN/topics.json" with { type: "json" };
import legacy from "../messages.zh-CN.json" with { type: "json" };

export const catalogs = Object.freeze({
  annotation,
  alerts,
  benchmarks,
  common,
  "dashboards-widgets": dashboardsWidgets,
  datasets,
  evaluators,
  experiments,
  gateway,
  home,
  observability,
  playground,
  prompts,
  scores,
  "settings-account": settingsAccount,
  shell,
  skills,
  topics,
});

export const legacyCatalog = Object.freeze(legacy);
export const catalogDomains = Object.freeze(Object.keys(catalogs));
