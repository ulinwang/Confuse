export const agents = {
  "kimi-code": "Kimi Code",
  codex: "Codex",
  "claude-code": "Claude Code",
  "deepseek-harness": "DeepSeek Harness",
  pi: "Pi",
  antigravity: "Antigravity",
  "antigravity-ide": "Antigravity IDE",
} as const;
export type Agent = keyof typeof agents;
export type Selection = { agent: Agent; root: string; history: boolean };
export type Installation = {
  agent: Agent; executable: string | null; root: string; rootReadable: boolean;
};
export const importErrors = {
  "permission-denied": "Permission denied",
  "directory-unavailable": "Session directory unavailable",
  "connection-failed": "Connection failed",
} as const;
export type Source = {
  selection: Selection;
  pending: boolean;
  active: boolean;
  importError: keyof typeof importErrors | null;
  preparation: { filesScanned: number; filesTotal: number | null } | null;
};

export type Draft = { root: string; selected: boolean; history: boolean; custom: boolean };
export type Drafts = Partial<Record<Agent, Draft>>;

// An accepted change invalidates even in-flight status reads. Carry only
// folder labels into the next view, never an old connection's actions.
export function connectionView(
  project: string, page: "setup" | "progress" = "setup", folders: Pick<Selection, "agent" | "root">[] = [],
) {
  return {
    queryKey: ["desktop-agent-sources", project, crypto.randomUUID()],
    page,
    folders: folders.map(({ agent, root }) => ({ agent, root })),
  };
}

// A rescan must not transfer consent to a different directory. Explicit folder
// choices are independent of discovery, even after unchecking a row.
export function reconcileFolders(drafts: Drafts, installations: Installation[]): Drafts {
  const next: Drafts = {};
  for (const agent of Object.keys(drafts) as Agent[]) {
    const draft = drafts[agent];
    if (draft && (draft.custom || installations.some(item =>
      item.agent === agent && item.rootReadable && item.root === draft.root))) {
      next[agent] = draft;
    }
  }
  return next;
}

export function agentSetup(
  installations: Installation[], sources: Source[] | undefined, drafts: Drafts, view?: ReturnType<typeof connectionView>,
) {
  const available: { agent: Agent; root: string; draft?: Draft; replacing: boolean }[] = [];
  const missing: { agent: Agent; installed: boolean }[] = [];
  const connections: { agent: Agent; root: string; source?: Source }[] = [];
  const selections: Selection[] = [];
  const waitingForStatus = sources === undefined;
  // A detected folder may differ from the current connection. On open, wait
  // for this view's first status before offering any folder as a new source.
  if (waitingForStatus && !view?.folders.length) {
    return { connections, available, missing, selections, waitingForStatus };
  }
  for (const agent of Object.keys(agents) as Agent[]) {
    const installation = installations.find(item => item.agent === agent);
    // Status also includes inactive directories from earlier connections.
    const source = sources?.find(item => item.selection.agent === agent &&
      (item.active || item.preparation || item.importError === "connection-failed"));
    // The backend has one current connection per agent and canonicalizes its
    // directory (e.g. /tmp becomes /private/tmp on macOS).
    const folder = view?.folders.find(item => item.agent === agent);
    if (view?.page === "progress" || (folder && waitingForStatus)) {
      if (folder) connections.push({ agent, root: source?.selection.root ?? folder.root, source });
      continue;
    }
    const draft = drafts[agent];
    if (source && !draft?.selected) {
      connections.push({ agent, root: source.selection.root, source });
      continue;
    }
    const root = draft?.root ?? (installation?.rootReadable ? installation.root : null);
    if (root) {
      available.push({ agent, root, draft, replacing: Boolean(source) });
      if (draft?.selected) selections.push({ agent, root, history: draft.history });
    } else {
      missing.push({ agent, installed: Boolean(installation?.executable) });
    }
  }
  return { connections, available, missing, selections, waitingForStatus };
}
