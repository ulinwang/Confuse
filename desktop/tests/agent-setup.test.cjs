const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { stripTypeScriptTypes } = require("node:module");
const path = require("node:path");
const test = require("node:test");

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
  const { agentSetup } = await setup;
  const request = { agent: "codex", root: "/tmp/codex", history: true };
  const selection = { ...request, root: "/private/tmp/codex" };
  const inactive = { selection, active: false };
  const unrelated = { selection: { agent: "pi", root: "/pi" }, active: true };
  const progress = (...sources) => agentSetup([codex], [inactive, unrelated, ...sources], {}, [request]);
  for (const status of [{ preparation: { filesScanned: 2, filesTotal: 5 } }, { active: true, pending: true }, { active: true }]) {
    const source = { selection, ...status };
    const rows = progress(source);
    assert.deepEqual(rows.connections, [{ agent: "codex", root: selection.root, source }]);
    assert.deepEqual(rows.selections, []);
    assert.deepEqual(rows.available, []);
  }
  assert.deepEqual(progress().connections, [{ agent: "codex", root: request.root, source: undefined }]);
});
