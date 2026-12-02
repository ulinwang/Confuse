const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { existsSync, readFileSync } = require("node:fs");
const path = require("node:path");
const test = require("node:test");

const domain = "skills";
const nextRoot = path.join(__dirname, "../next");
const catalogPath = path.join(nextRoot, "overlay/src/confuse/i18n/catalogs/zh-CN/skills.json");
const catalog = JSON.parse(readFileSync(catalogPath, "utf8"));
const messages = "../next/overlay/src/confuse/i18n/messages.mjs";
const web = path.join(nextRoot, ".workspace/web");
const hasStagedSkills = existsSync(path.join(web, "confuse-upstream.json")) &&
  existsSync(path.join(web, "confuse-aliases.json")) &&
  existsSync(path.join(nextRoot, ".source"));

function staged(file) {
  return readFileSync(path.join(web, "src", file), "utf8");
}

function upstream(file) {
  return execFileSync("git", ["-C", path.join(nextRoot, ".source"), "show", `9eea2e60a1222936d78a28a0f0b2cafe690fc2a5:${file}`], { encoding: "utf8" });
}

test("Skills owns all three routes and passes the domain baseline audit", async () => {
  const { localizationDomains, routeOwners } = await import("../next/localization/manifest.mjs");
  const entry = localizationDomains.find((candidate) => candidate.domain === domain);
  assert(entry);
  assert.equal(entry.coverage.pending, false);
  assert.deepEqual(routeOwners.filter((owner) => owner.owner === domain).map((owner) => owner.route), [
    "project/[projectId]/skills/index.tsx",
    "project/[projectId]/skills/new.tsx",
    "project/[projectId]/skills/[skillName].tsx",
  ]);
  assert.equal(typeof (await import(`../next/localization/adapters/${domain}.mjs`)).adapt, "function");
  const report = (await import("../next/localization/audit.mjs")).auditLocalization();
  assert.deepEqual(report.errors.filter((error) => error.includes(domain)), []);
  assert(report.resolvedDynamicKeys.some((item) => item.domain === domain && item.expression === "fallback" && item.keyCount === 2));
});

test("Skills catalog preserves every English key and all named placeholders", async () => {
  const { translateMessage } = await import(messages);
  const { placeholders } = await import("../next/localization/audit.mjs");
  assert(Object.keys(catalog).length >= 300);
  for (const [key, translation] of Object.entries(catalog)) {
    assert.equal(typeof translation, "string");
    assert(translation.length > 0, key);
    assert.deepEqual(placeholders(key), placeholders(translation), key);
    assert.equal(translateMessage("en", key, { domain, collectMissing: false }), key, key);
    assert(!translation.includes("skill(s)"), key);
    assert(!translation.includes("file(s)"), key);
  }
  assert.equal(catalog.Skills, "技能");
  assert.equal(catalog.Label, "标签");
  assert.equal(catalog.Tag, "标记");
  assert.equal(catalog.Usage, "用量");
});

test("Skills import, file and change counts are natural in Chinese and grammatical in English", async () => {
  const { translateMessage } = await import(messages);
  const cases = [
    ["Import {count} skill", "Import {count} skills", (count) => `导入 ${count} 个技能`],
    ["Imported {count} skill", "Imported {count} skills", (count) => `已导入 ${count} 个技能`],
    ["{count} file", "{count} files", (count) => `${count} 个文件`],
    ["{count} changed file", "{count} changed files", (count) => `已更改 ${count} 个文件`],
    ["{count} skill found · {selected} selected", "{count} skills found · {selected} selected", (count) => `找到 ${count} 个技能 · 已选择 2 个`],
  ];
  for (const [one, other, chinese] of cases) {
    for (const count of [0, 1, 2]) {
      const key = count === 1 ? one : other;
      assert.equal(translateMessage("en", key, { domain, substitutions: { count, selected: 2 }, collectMissing: false }), key.replaceAll("{count}", String(count)).replaceAll("{selected}", "2"));
      assert.equal(translateMessage("zh-CN", key, { domain, substitutions: { count, selected: 2 }, collectMissing: false }), chinese(count));
    }
  }
  assert.equal(catalog["{visible} of {total} skills shown · {selected} selected"], "显示 {visible}/{total} 个技能 · 已选择 {selected} 个");
});

test("Skills quoted messages, unknown errors and raw values retain exact English fallback", async () => {
  const { translateMessage } = await import(messages);
  const quoted = [
    "Install skills into your agent's skills directory with the CLI or fetch them with the Langfuse SDK.",
    "A skill named \"{name}\" already exists. Choose a different name.",
    "Versions must keep the name \"{name}\". Reset the name or create a new skill.",
  ];
  for (const key of quoted) {
    assert.equal(translateMessage("en", key, { domain, substitutions: { name: "team/skill 中文" }, collectMissing: false }), key.replaceAll("{name}", "team/skill 中文"));
    assert.equal(translateMessage("zh-CN", key, { domain, substitutions: { name: "team/skill 中文" }, collectMissing: false }), catalog[key].replaceAll("{name}", "team/skill 中文"));
  }
  for (const raw of ["upstream compiler diagnostic: {notAPlaceholder}", "RAW_SERVER_ENUM", "trace_01J / observation_02K"]) {
    assert.equal(translateMessage("zh-CN", raw, { domain, collectMissing: false }), raw);
  }
});

test("Skills rich text and finite diff enums preserve structured and unknown values", async () => {
  const { translateRichMessage, translateEnumLabel } = await import(messages);
  const name = { code: "team/skill 中文" };
  const deleted = translateRichMessage("zh-CN", "This permanently deletes {name}, including all versions and labels. Requests to fetch any version of this skill will fail. This action cannot be undone.", {
    domain, substitutions: { name }, collectMissing: false,
  });
  assert(deleted.includes(name));
  assert(deleted.join("") !== name.code);
  const lockFile = { code: "langfuse-skills-lock.json" };
  const install = translateRichMessage("zh-CN", "Commit {lockFile} to share your selection. Updates follow labels; pinned versions stay fixed.", {
    domain, substitutions: { lockFile }, collectMissing: false,
  });
  assert(install.includes(lockFile));
  const labels = { Added: "Added", Modified: "Modified", Removed: "Removed", Unchanged: "Unchanged" };
  assert.deepEqual(Object.keys(labels).map((value) => translateEnumLabel("zh-CN", domain, value, labels, { collectMissing: false })), ["已添加", "已修改", "已移除", "未更改"]);
  assert.equal(translateEnumLabel("zh-CN", domain, "SERVER_STATUS", labels, { collectMissing: false }), "SERVER_STATUS");
});

test("Skills version history retains date and time in English and Chinese", async () => {
  const { formatLocaleDate } = await import(messages);
  const date = new Date("2026-01-02T03:04:05.000Z");
  const options = {
    timeZone: "UTC",
    year: "numeric",
    month: "numeric",
    day: "numeric",
    hour: "numeric",
    minute: "numeric",
    second: "numeric",
  };
  for (const locale of ["en", "zh-CN"]) {
    const formatted = formatLocaleDate(locale, date, options);
    assert.match(formatted, /0?3:04:05/, `${locale} lost the time: ${formatted}`);
    assert(formatted.includes("2026"), `${locale} lost the date: ${formatted}`);
  }
  const adapter = readFileSync(path.join(nextRoot, "localization/adapters/skills.mjs"), "utf8");
  const dateOptions = '{ year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" }';
  assert.equal(adapter.split(`formatDate(createdAt, ${dateOptions})`).length - 1, 2);
});

test("Skills selector lowercasing is independent of a Turkish host locale", () => {
  assert.equal("Install to".toLocaleLowerCase("tr-TR"), "ınstall to");
  assert.equal("Install to".toLowerCase(), "install to");
  const adapter = readFileSync(path.join(nextRoot, "localization/adapters/skills.mjs"), "utf8");
  assert(adapter.includes("label.toLowerCase()"));
  assert(!adapter.includes("label.toLocaleLowerCase()"));
  if (hasStagedSkills) {
    const selector = staged("features/skills/components/SkillCliSelector.tsx");
    assert(selector.includes("label.toLowerCase()"));
    assert(!selector.includes("label.toLocaleLowerCase()"));
  }
});

test("Skills finite import fallback and exact reviewed ignores are explicit", async () => {
  const { localizationDomains } = await import("../next/localization/manifest.mjs");
  const coverage = localizationDomains.find((candidate) => candidate.domain === domain).coverage;
  assert.deepEqual(coverage.dynamicKeys, [{
    domain,
    expression: "fallback",
    keys: ["Could not scan this source. Please try again.", "Import failed. Please try again."],
  }]);
  assert.equal(new Set(coverage.reviewedIgnores.map((rule) => `${rule.file}\0${rule.text}\0${rule.kind ?? ""}`)).size, coverage.reviewedIgnores.length);
  assert(coverage.reviewedIgnores.every((rule) => rule.file && rule.text && rule.reason));
  assert(coverage.reviewedIgnores.some((rule) => rule.file === "packages/shared/src/features/skills/types.ts" && rule.reason === "server-value"));
});

test("Staged Skills commands, prompts, files and shared validation remain upstream-identical", { skip: !hasStagedSkills }, () => {
  const cliImport = "features/skills/components/CliSkillImportInstructions.tsx";
  const installOptions = "features/skills/components/SkillInstallationOptions.tsx";
  for (const file of [cliImport, installOptions]) {
    const before = upstream(`web/src/${file}`);
    const after = staged(file);
    for (const match of before.matchAll(/^  const (?:command|prompt) = `[\s\S]*?`;$/gm)) assert(after.includes(match[0]), match[0]);
  }
  const installDialog = "features/skills/components/InstallSkillDialog.tsx";
  assert(staged(installDialog).includes('value="langfuse skills update"'));
  assert(upstream(`web/src/${installDialog}`).includes('value="langfuse skills update"'));
  const cliSetup = "features/skills/components/CliSetupAccordion.tsx";
  for (const command of ["npm install -g @langfuse/cli", "export LANGFUSE_PUBLIC_KEY='pk-lf-...'\\nexport LANGFUSE_SECRET_KEY='sk-lf-...'\\nexport LANGFUSE_HOST=${shellQuote(host)}"]) {
    assert(upstream(`web/src/${cliSetup}`).includes(command));
    assert(staged(cliSetup).includes(command));
  }
  const editor = "features/skills/components/SkillEditor.tsx";
  const initial = '"---\\nname: my-skill\\ndescription: Describe when and how to use this skill.\\n---\\n\\n# Instructions\\n\\nAdd instructions for the agent here.\\n"';
  assert(upstream(`web/src/${editor}`).includes(initial));
  assert(staged(editor).includes(initial));
  for (const file of ["packages/shared/src/features/skills/types.ts", "web/src/features/skills/utils/archive-import.ts"]) {
    const adapted = file.startsWith("packages/")
      ? readFileSync(path.join(nextRoot, ".workspace", file), "utf8")
      : staged(file.slice("web/src/".length));
    assert.equal(adapted, upstream(file), file);
  }
});

test("Staged Skills route closure has zero owned unreviewed candidates or dynamics", { skip: !hasStagedSkills }, async () => {
  const { collectRouteCoverage, evaluateRouteCoverage } = await import("../next/localization/route-coverage.mjs");
  const { catalogs, legacyCatalog } = await import("../next/overlay/src/confuse/i18n/catalog.mjs");
  const closures = collectRouteCoverage(web);
  const result = evaluateRouteCoverage(closures, { catalogs, legacy: legacyCatalog });
  const ownedFiles = new Set(closures.files.filter((file) => file.owners.includes(domain)).map((file) => file.file));
  assert.deepEqual(result.unreviewed.filter((candidate) => candidate.owner === domain), []);
  assert.deepEqual(result.dynamicCalls.filter((call) => call.owner === domain), []);
  assert.deepEqual(result.errors.filter((error) => [...ownedFiles].some((file) => error.startsWith(`${file}:`)) || error.includes("skills/")), []);
});
