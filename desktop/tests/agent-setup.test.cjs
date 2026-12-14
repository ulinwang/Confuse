const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { createRequire, stripTypeScriptTypes } = require("node:module");
const path = require("node:path");
const test = require("node:test");
const { QueryClient } = createRequire(path.join(__dirname, "../next/package.json"))("@tanstack/react-query");

const source = readFileSync(path.join(__dirname, "../next/overlay/src/confuse/agentSetup.ts"), "utf8");
const setup = import("data:text/javascript;base64," + Buffer.from(stripTypeScriptTypes(source)).toString("base64"));
const codex = { agent: "codex", root: "/demo/codex", rootReadable: true, executable: null };
const claude = { agent: "claude-code", root: "/demo/claude", rootReadable: false, executable: "/bin/claude" };
const draft = { root: codex.root, selected: true, history: false, custom: false };

test("only readable session folders are selectable, all other agents remain available manually", async () => {
  const { agentSetup, agents } = await setup;
  const { available, missing, selections } = agentSetup([codex, claude], [], {});
  assert.deepEqual(available.map(row => row.agent), ["codex"]);
  assert.deepEqual(selections, []);
  assert.equal(missing.length, Object.keys(agents).length - 1);
  assert.deepEqual(missing.find(item => item.agent === "claude-code"), { agent: "claude-code", installed: true });
  assert.deepEqual(agentSetup([], [], {}).missing.map(item => item.agent), Object.keys(agents));
});

test("each history opt-in applies only to its selected agent and folder", async () => {
  const { agentSetup } = await setup;
  const { selections } = agentSetup([codex, claude], [], {
    codex: draft,
    "claude-code": { ...draft, root: "/custom", history: true, custom: true },
    pi: { ...draft, root: "/pi", selected: false, custom: true },
  });
  assert.deepEqual(selections, [
    { agent: "codex", root: codex.root, history: false },
    { agent: "claude-code", root: "/custom", history: true },
  ]);
});

test("rescan preserves manual paths but never silently reassigns a detected folder", async () => {
  const { reconcileFolders } = await setup;
  const custom = { ...draft, custom: true, root: "/custom", selected: false };
  const drafts = { codex: { ...draft, history: true }, pi: custom };
  assert.deepEqual(reconcileFolders(drafts, [codex]), drafts);
  for (const scan of [[], [{ ...codex, root: "/new" }], [{ ...codex, rootReadable: false }]]) {
    assert.deepEqual(reconcileFolders(drafts, scan), { pi: custom });
  }
});

test("active, queued and failed connections are managed separately and never silently resubmitted", async () => {
  const { agentSetup } = await setup;
  const old = { selection: { agent: "codex", root: "/old", history: false }, active: false };
  for (const status of [{ active: true }, { preparation: { filesScanned: 0, filesTotal: null } }, { importError: "connection-failed" }]) {
    const source = { ...old, ...status };
    const rows = agentSetup([codex], [old, source], {});
    assert.deepEqual(rows.connections, [{ agent: "codex", root: "/old", source }]);
    assert.deepEqual(rows.available, []);
    assert.deepEqual(rows.selections, []);
    const editing = agentSetup([codex], [old, source], { codex: { ...draft, custom: true } });
    assert.equal(editing.available[0].replacing, true);
    assert.deepEqual(editing.selections, [{ agent: "codex", root: codex.root, history: false }]);
  }
});

test("progress follows the submitted agents across canonical paths, preparation, and cancellation", async () => {
  const { agentSetup, connectionView } = await setup;
  const request = { agent: "codex", root: "/tmp/codex", history: true };
  const selection = { ...request, root: "/private/tmp/codex" };
  const inactive = { selection, active: false };
  const unrelated = { selection: { agent: "pi", root: "/pi" }, active: true };
  const view = connectionView("local", "progress", [request]);
  const progress = (...sources) => agentSetup([codex], [inactive, unrelated, ...sources], {}, view);
  for (const status of [{ preparation: { filesScanned: 2, filesTotal: 5 } }, { active: true, pending: true }, { active: true }]) {
    const source = { selection, ...status };
    const rows = progress(source);
    assert.deepEqual(rows.connections, [{ agent: "codex", root: selection.root, source }]);
    assert.deepEqual(rows.selections, []);
    assert.deepEqual(rows.available, []);
  }
  assert.deepEqual(progress().connections, [{ agent: "codex", root: request.root, source: undefined }]);
});

const replacement = { agent: "codex", root: "/new", history: true };
const oldSource = { selection: { ...replacement, root: "/old" }, active: true };

test("reopening setup never offers a detected or manual replacement before the first status succeeds", async () => {
  const { agentSetup, connectionView } = await setup;
  const client = new QueryClient();
  const view = connectionView("local");
  const { queryKey } = view;
  const rows = () => agentSetup([codex], client.getQueryData(queryKey), {}, view);
  const assertWaiting = () => {
    const pending = rows();
    assert.equal(pending.waitingForStatus, true);
    assert.deepEqual(pending.available, []);
    assert.deepEqual(pending.missing, []);
    assert.deepEqual(pending.selections, []);
  };
  assertWaiting();
  await assert.rejects(client.fetchQuery({
    queryKey, queryFn: async () => { throw new Error("Status unavailable"); },
  }), /Status unavailable/);
  assertWaiting();
  await client.fetchQuery({ queryKey, queryFn: async () => [oldSource] });
  assert.equal(rows().waitingForStatus, false);
  assert.deepEqual(rows().connections, [{ agent: "codex", root: "/old", source: oldSource }]);
  assert.deepEqual(rows().available, []);
});

test("first launch unlocks detected folders and manual setup after an empty status response", async () => {
  const { agentSetup, connectionView } = await setup;
  const view = connectionView("local");
  const pending = agentSetup([], undefined, {}, view);
  assert.equal(pending.waitingForStatus, true);
  assert.deepEqual(pending.missing, []);
  const ready = agentSetup([codex], [], {}, view);
  assert.equal(ready.waitingForStatus, false);
  assert.deepEqual(ready.available.map(row => row.agent), ["codex"]);
  assert.ok(ready.missing.some(row => row.agent === "pi"));
});

test("a queued replacement immediately shows its folder while both old and new status reads are pending", async () => {
  const { agentSetup, connectionView } = await setup;
  const client = new QueryClient();
  const initial = connectionView("local");
  await client.fetchQuery({ queryKey: initial.queryKey, queryFn: async () => [oldSource] });
  const old = Promise.withResolvers();
  const refresh = client.fetchQuery({ queryKey: initial.queryKey, queryFn: () => old.promise });
  const progress = connectionView("local", "progress", [replacement]);
  const current = Promise.withResolvers();
  const firstStatus = client.fetchQuery({ queryKey: progress.queryKey, queryFn: () => current.promise });
  const rows = () => agentSetup([], client.getQueryData(progress.queryKey), {}, progress);
  assert.equal(progress.page, "progress");
  assert.equal(rows().waitingForStatus, true);
  assert.deepEqual(rows().connections, [{ agent: "codex", root: "/new", source: undefined }]);

  old.resolve([oldSource]);
  await refresh;
  assert.equal(rows().waitingForStatus, true);
  assert.equal(rows().connections[0].source, undefined);
  const confirmed = { selection: { ...replacement, root: "/private/new" }, active: true };
  current.resolve([confirmed]);
  await firstStatus;
  assert.equal(rows().waitingForStatus, false);
  assert.deepEqual(rows().connections, [{ agent: "codex", root: "/private/new", source: confirmed }]);
});

test("a failed first status read exposes no stale actions and a later empty response confirms disconnection", async () => {
  const { agentSetup, connectionView } = await setup;
  const client = new QueryClient();
  const previous = connectionView("local", "progress", [replacement]);
  await client.fetchQuery({ queryKey: previous.queryKey, queryFn: async () => [oldSource] });
  const progress = connectionView("local", "progress", [replacement]);
  const { queryKey } = progress;
  const rows = () => agentSetup([], client.getQueryData(queryKey), {}, progress);
  await assert.rejects(client.fetchQuery({
    queryKey, queryFn: async () => { throw new Error("Status unavailable"); },
  }), /Status unavailable/);
  assert.equal(rows().waitingForStatus, true);
  assert.deepEqual(rows().connections, [{ agent: "codex", root: "/new", source: undefined }]);
  await client.fetchQuery({ queryKey, queryFn: async () => [] });
  assert.equal(rows().waitingForStatus, false);
  assert.equal(rows().connections[0].source, undefined);
});

test("retry and disconnect keep other drafts but hide previous actions until the next status arrives", async () => {
  const { agentSetup, connectionView } = await setup;
  const drafts = { pi: { ...draft, root: "/pi", custom: true } };
  for (const source of [oldSource, { ...oldSource, active: false, importError: "connection-failed" }]) {
    const before = agentSetup([codex], [source], drafts);
    const view = connectionView("local", "setup", before.connections);
    const pending = agentSetup([codex], undefined, drafts, view);
    assert.equal(pending.waitingForStatus, true);
    assert.deepEqual(pending.connections, [{ agent: "codex", root: "/old", source: undefined }]);
    assert.deepEqual(pending.selections, [{ agent: "pi", root: "/pi", history: false }]);
    assert.deepEqual(pending.available.map(row => row.agent), ["pi"]);
    assert.deepEqual(agentSetup([codex], [], drafts, view).connections, []);
    assert.deepEqual(agentSetup([codex], [oldSource], drafts, view).connections[0].source, oldSource);
  }
});
