const backend = new Set([
  "desktop.get-state", "desktop.complete-onboarding", "desktop.set-port",
  "agents.scan", "agents.status", "agents.connect", "agents.disable", "agents.retry",
  "notifications.list", "notifications.mark-read",
  "recap.state", "recap.configure", "recap.run", "recap.list", "recap.decide",
  "plugins.list", "plugins.enable", "plugins.disable", "plugins.authorize", "plugins.revoke", "plugins.uninstall",
  "projects.create", "keys.create", "keys.list", "keys.revoke",
  "dashboard.summary", "traces.list", "traces.get", "traces.delete",
  "sessions.list", "scores.list", "scores.put",
  "workspace.list", "workspace.save", "workspace.delete", "workspace.labels", "workspace.metrics", "workspace.export",
  "workspace.playground", "workspace.run-experiment", "workspace.evaluate",
  "harbor.settings", "harbor.doctor", "harbor.save-profile", "harbor.test-profile", "harbor.remove-profile",
  "harbor.prepare-source", "harbor.preview", "harbor.discard-preview", "harbor.start", "harbor.rerun", "harbor.list", "harbor.detail",
  "harbor.cancel", "harbor.artifact", "harbor.retry-cleanup",
  "topics.list", "topics.estimate", "topics.save", "topics.change", "topics.delete", "topics.result", "topics.history"
]);
const shell = new Set(["desktop.get-preferred-languages", "desktop.pick-directory", "desktop.pick-plugin", "desktop.harbor-pick-source", "desktop.harbor-export", "desktop.copy", "desktop.download-export", "desktop.open-benchmark-source", "desktop.hide", "desktop.quit", "desktop.uninstall"]);
module.exports = { backend, shell };
