const components = "features/skills/components/";
const hookedFiles = new WeakMap();

function hook(context, file, anchor, names = "t") {
  let files = hookedFiles.get(context);
  if (!files) {
    files = new Set();
    hookedFiles.set(context, files);
  }
  if (!files.has(file)) {
    context.localeHook(file);
    files.add(file);
  }
  context.replace(file, anchor, `${anchor}\n  const { ${names} } = useDesktopLocale("skills");`);
}

function hookBefore(context, file, anchor, names = "t") {
  let files = hookedFiles.get(context);
  if (!files) {
    files = new Set();
    hookedFiles.set(context, files);
  }
  if (!files.has(file)) {
    context.localeHook(file);
    files.add(file);
  }
  context.replace(file, anchor, `  const { ${names} } = useDesktopLocale("skills");\n${anchor}`);
}

function allow(context, file, before, after, keys) {
  context.replace(file, before, after, { allowSourceKeys: keys });
}

export function adapt(context) {
  const { replace, replaceAll } = context;

  const skillsPage = components + "SkillsPage.tsx";
  replaceAll(skillsPage, "title: \"Skills\"", "title: t(\"Skills\")", 1);
  hook(context, skillsPage, "export function SkillsPage() {");
  replaceAll(skillsPage, "text=\"Skill tracing requires v4\"", "text={t(\"Skill tracing requires v4\")}", 1);
  replaceAll(skillsPage, "title=\"You can still create and use skills in the legacy view.\"", "title={t(\"You can still create and use skills in the legacy view.\")}", 1);
  replace(skillsPage,
    '                "Create, version, and distribute reusable agent skills from one place.",',
    '                t("Create, version, and distribute reusable agent skills from one place."),');
  hook(context, skillsPage, "}: SkillsHeaderActionsProps) {");
  replaceAll(skillsPage, "text=\"Automations\"", "text={t(\"Automations\")}", 1);
  replaceAll(skillsPage, "ariaLabel=\"Use skill\"", "ariaLabel={t(\"Use skill\")}", 1);
  replaceAll(skillsPage, "title: \"Install with CLI\"", "title: t(\"Install with CLI\")", 1);
  replaceAll(skillsPage, "title: \"Create manually\"", "title: t(\"Create manually\")", 1);
  replaceAll(skillsPage, "title: \"Create with Halo\"", "title: t(\"Create with Halo\")", 1);
  replace(skillsPage,
    '                        "Halo asks what you need and writes the skill with you.",',
    '                        t("Halo asks what you need and writes the skill with you."),');
  replaceAll(skillsPage, "title: \"Import skills\"", "title: t(\"Import skills\")", 1);
  replaceAll(skillsPage, "text=\"Use skill\"", "text={t(\"Use skill\")}", 1);
  replaceAll(skillsPage, "ariaLabel=\"New skill\"", "ariaLabel={t(\"New skill\")}", 1);
  replaceAll(skillsPage, "text=\"New skill\"", "text={t(\"New skill\")}", 1);
  replace(skillsPage, '{ reason: "Loading installation options" }', '{ reason: t("Loading installation options") }');
  replace(skillsPage, 'reason: "Halo is still working on another request."', 'reason: t("Halo is still working on another request.")');
  hook(context, skillsPage, "}) {\n  const utils = api.useUtils();", "t, rich");
  replaceAll(skillsPage, "header: \"Name\"", "header: t(\"Name\")", 1);
  replaceAll(skillsPage, "header: \"Description\"", "header: t(\"Description\")", 1);
  replaceAll(skillsPage, "header: \"Latest version\"", "header: t(\"Latest version\")", 1);
  replaceAll(skillsPage, "header: \"Production version\"", "header: t(\"Production version\")", 1);
  replaceAll(skillsPage, "header: \"Tags\"", "header: t(\"Tags\")", 1);
  replaceAll(skillsPage, "header: \"Latest version created\"", "header: t(\"Latest version created\")", 1);
  replaceAll(skillsPage, "title: \"Delete skill\"", "title: t(\"Delete skill\")", 1);
  replaceAll(skillsPage, "title=\"Delete skill\"", "title={t(\"Delete skill\")}", 1);
  replaceAll(skillsPage, "label: \"Delete skill\"", "label: t(\"Delete skill\")", 1);
  replaceAll(skillsPage, "emptyValue: \"Not set\"", "emptyValue: t(\"Not set\")", 1);
  replaceAll(skillsPage, "noResultsMessage=\"No skills match your search or filters.\"", "noResultsMessage={t(\"No skills match your search or filters.\")}", 1);
  replace(skillsPage, '{ reason: "You do not have write access" }', '{ reason: t("You do not have write access") }');
  allow(context, skillsPage,
    `                  <p className="text-muted-foreground">
                    This permanently deletes{" "}
                    <code className="ph-no-capture text-foreground font-bold break-all">
                      {name}
                    </code>
                    , including all versions and labels. Requests to fetch any
                    version of this skill will fail. This action cannot be
                    undone.
                  </p>`,
    `                  <p className="text-muted-foreground">
                    {rich("This permanently deletes {name}, including all versions and labels. Requests to fetch any version of this skill will fail. This action cannot be undone.", {
                      name: <code className="ph-no-capture text-foreground font-bold break-all">{name}</code>,
                    })}
                  </p>`,
    ["This permanently deletes {name}, including all versions and labels. Requests to fetch any version of this skill will fail. This action cannot be undone."]);
  replace(skillsPage, '    skillsFilterConfig,', '    localizedFilterConfig,');
  replace(skillsPage, 'registry={SKILLS_FIELD_REGISTRY}', 'registry={skillFieldRegistry}');
  replace(skillsPage, '  const queryFilter = useSidebarFilterState(', `  const localizedFilterConfig = useMemo(() => skillsFilterConfig(t), [t]);
  const skillFieldRegistry = useMemo(() => SKILLS_FIELD_REGISTRY(t), [t]);
  const queryFilter = useSidebarFilterState(`);
  hookBefore(context, skillsPage, "  if (!canCreate) {");
  replaceAll(skillsPage, "title=\"You do not have write access\"", "title={t(\"You do not have write access\")}", 1);
  replaceAll(skillsPage, '/> New skill', '/> {t("New skill")}', 2);
  hookBefore(context, skillsPage, "  return (\n    <SplashScreen");
  replaceAll(skillsPage, "title=\"Get Started with Skills\"", "title={t(\"Get Started with Skills\")}", 1);
  replaceAll(skillsPage, "description=\"Create, version, and distribute reusable agent skills from one place. Start with a new skill or import the skills your team already uses.\"", "description={t(\"Create, version, and distribute reusable agent skills from one place. Start with a new skill or import the skills your team already uses.\")}", 1);
  replaceAll(skillsPage, "label: \"New skill\"", "label: t(\"New skill\")", 1);
  replaceAll(skillsPage, "label: \"Import skills\"", "label: t(\"Import skills\")", 1);
  replaceAll(skillsPage, "text=\"Import skills\"", "text={t(\"Import skills\")}", 1);
  replaceAll(skillsPage, "title: \"Manage Skills\"", "title: t(\"Manage Skills\")", 1);
  replaceAll(skillsPage, "title: \"Track skill usage\"", "title: t(\"Track skill usage\")", 1);
  replaceAll(skillsPage, "title: \"Version and iterate\"", "title: t(\"Version and iterate\")", 1);
  replaceAll(skillsPage, "title: \"Use via CLI or SDK\"", "title: t(\"Use via CLI or SDK\")", 1);
  replace(skillsPage, '            "Create a new skill directly in the Langfuse UI, upload existing skill files, or push skills from your repository with the CLI.",', '            t("Create a new skill directly in the Langfuse UI, upload existing skill files, or push skills from your repository with the CLI."),');
  replace(skillsPage, '            "See which skills your agents actually load and explore the traces where they are used.",', '            t("See which skills your agents actually load and explore the traces where they are used."),');
  replace(skillsPage, '            "Save changes as immutable versions and use labels to control which version your agents receive.",', '            t("Save changes as immutable versions and use labels to control which version your agents receive."),');
  replace(skillsPage, '            "Install skills into your agent\'s skills directory with the CLI or fetch them with the Langfuse SDK.",', '            t("Install skills into your agent\'s skills directory with the CLI or fetch them with the Langfuse SDK."),');
  allow(context, skillsPage,
    `          Ask a project member with write access to create or import your first
          skill.`,
    '          {t("Ask a project member with write access to create or import your first skill.")}',
    ["Ask a project member with write access to create or import your first skill."]);

  const filterConfig = "features/skills/constants/skillsFilterConfig.ts";
  replace(filterConfig, "export const skillsFilterConfig: FilterConfig = {", "export const skillsFilterConfig = (t: (message: string) => string): FilterConfig => ({");
  replace(filterConfig, "};\n\nexport const SKILLS_FIELD_REGISTRY", "})\n\nexport const SKILLS_FIELD_REGISTRY");
  replace(filterConfig, "export const SKILLS_FIELD_REGISTRY = fieldRegistryFromColumns(columns, {", "export const SKILLS_FIELD_REGISTRY = (t: (message: string) => string) => fieldRegistryFromColumns(columns, {");
  replace(filterConfig, 'freeTextScopeLabel: "skill names and descriptions"', 'freeTextScopeLabel: t("skill names and descriptions")');
  replaceAll(filterConfig, "label: \"Tags\"", "label: t(\"Tags\")", 1);
  replaceAll(filterConfig, "label: \"Frontmatter\"", "label: t(\"Frontmatter\")", 1);
  replace(filterConfig,
    '        "Filter by any key in the SKILL.md frontmatter. Nested keys use dots, e.g. metadata.author.",',
    '        t("Filter by any key in the SKILL.md frontmatter. Nested keys use dots, e.g. metadata.author."),');

  const editorPage = components + "SkillEditorPage.tsx";
  hook(context, editorPage, "export function NewSkillPage() {");
  replaceAll(editorPage, "title=\"Continue your draft?\"", "title={t(\"Continue your draft?\")}", 1);
  replaceAll(editorPage, "text=\"You have an unsaved skill draft from earlier in this tab.\"", "text={t(\"You have an unsaved skill draft from earlier in this tab.\")}", 1);
  replaceAll(editorPage, "closeLabel=\"Start new\"", "closeLabel={t(\"Start new\")}", 1);
  replaceAll(editorPage, "label: \"Continue draft\"", "label: t(\"Continue draft\")", 1);
  replace(editorPage, 'metadata?.name.trim() ? metadata.name : "Create skill"', 'metadata?.name.trim() ? metadata.name : t("Create skill")');
  replace(editorPage,
    '                    "The skill name and description are parsed from the frontmatter in SKILL.md.",',
    '                    t("The skill name and description are parsed from the frontmatter in SKILL.md."),');
  replaceAll(editorPage, '{ name: "Skills", href:', '{ name: t("Skills"), href:', 3);
  replaceAll(editorPage, "name: \"New skill\"", "name: t(\"New skill\")", 1);
  hook(context, editorPage, "}) {\n  const draftKey = skillDraftStorageKey(projectId, skillName);");
  replaceAll(editorPage, "name: \"Editor\"", "name: t(\"Editor\")", 2);
  replaceAll(editorPage, ">Could not load your saved draft.<", ">{t(\"Could not load your saved draft.\")}<", 1);
  replaceAll(editorPage, "text=\"Retry\"", "text={t(\"Retry\")}", 1);
  replaceAll(editorPage, "text=\"Discard draft\"", "text={t(\"Discard draft\")}", 1);
  hookBefore(context, editorPage, "  const router = useRouter();\n  const [draft, setDraft]");
  replace(editorPage,
    '          description: "Edit SKILL.md to change the skill name.",',
    '          description: t("Edit SKILL.md to change the skill name."),');
  replace(editorPage, '<div className="p-6 text-sm">Skill version not found.</div>', '<div className="p-6 text-sm">{t("Skill version not found.")}</div>');
  replace(editorPage, '  }, [error, skill.isPending, history.isPending]);', '  }, [error, skill.isPending, history.isPending, t]);');
  replace(editorPage, '            "Draft discarded",', '            t("Draft discarded"),');
  allow(context, editorPage, '            `Version ${baseVersion} this draft was based on no longer exists.`,', '            t("Version {version} this draft was based on no longer exists.", { version: baseVersion }),', ["Version {version} this draft was based on no longer exists."]);
  replace(editorPage, '            "Could not resume draft",', '            t("Could not resume draft"),');
  replace(editorPage, 'error instanceof Error ? error.message : "Please try again."', 'error instanceof Error ? error.message : t("Please try again.")');

  const editor = components + "SkillEditor.tsx";
  hook(context, editor, "}) {\n  const dirty = useStore(store, (state) => state.dirty);");
  allow(context, editor,
    '      : `Add valid YAML frontmatter with a name in SKILL.md. ${SKILL_NAME_RULES}`;',
    '      : t("Add valid YAML frontmatter with a name in SKILL.md. {rules}", { rules: t("Use 1–64 characters: lowercase letters, numbers, and single hyphens between words. Names cannot start or end with a hyphen.") });',
    ["Add valid YAML frontmatter with a name in SKILL.md. {rules}", "Use 1–64 characters: lowercase letters, numbers, and single hyphens between words. Names cannot start or end with a hyphen."]);
  allow(context, editor, '  }, [skillMarkdown, metadata]);', `  }, [skillMarkdown, metadata, t]);
  const localizedMetadataNameError = metadata?.nameError
    ? metadata.nameError === SKILL_NAME_RULES
      ? t("Use 1–64 characters: lowercase letters, numbers, and single hyphens between words. Names cannot start or end with a hyphen.")
      : t("Fix the YAML frontmatter in SKILL.md. {rules}", { rules: t("Use 1–64 characters: lowercase letters, numbers, and single hyphens between words. Names cannot start or end with a hyphen.") })
    : null;`,
    ["Use 1–64 characters: lowercase letters, numbers, and single hyphens between words. Names cannot start or end with a hyphen.", "Fix the YAML frontmatter in SKILL.md. {rules}"]);
  replace(editor, '    if (!createsNewSkill || nameError) return nameError;', '    if (!createsNewSkill || nameError) return localizedMetadataNameError ?? nameError;');
  allow(context, editor,
    '      return `A skill named "${draftName}" already exists. Choose a different name.`;',
    '      return t("A skill named \\"{name}\\" already exists. Choose a different name.", { name: draftName });',
    ['A skill named "{name}" already exists. Choose a different name.']);
  replace(editor, '      return "Could not check whether this skill name is available. Please try again.";', '      return t("Could not check whether this skill name is available. Please try again.");');
  replace(editor, '    draftName,\n  ]);', '    draftName,\n    localizedMetadataNameError,\n    t,\n  ]);');
  allow(context, editor,
    '      ? `Versions must keep the name "${name}". Reset the name or create a new skill.`',
    '      ? t("Versions must keep the name \\"{name}\\". Reset the name or create a new skill.", { name })',
    ['Versions must keep the name "{name}". Reset the name or create a new skill.']);
  replace(editor, '        ? "Edit the skill to create a new version"', '        ? t("Edit the skill to create a new version")');
  replace(editor, '    : "You do not have write access";', '    : t("You do not have write access");');
  replaceAll(editor, "title: \"Skill version created\"", "title: t(\"Skill version created\")", 1);
  replace(editor, '    "Failed to create skill version",', '    t("Failed to create skill version"),');
  replaceAll(editor, "title: \"Skill labels updated\"", "title: t(\"Skill labels updated\")", 1);
  replace(editor, '    "Failed to update skill labels",', '    t("Failed to update skill labels"),');
  replaceAll(editor, "title: \"Skill tags updated\"", "title: t(\"Skill tags updated\")", 1);
  replaceAll(editor, "description: \"All versions now use the selected tags.\"", "description: t(\"All versions now use the selected tags.\")", 1);
  replace(editor, '    "Failed to update skill tags",', '    t("Failed to update skill tags"),');
  replace(editor, '    "Download failed",', '    t("Download failed"),');
  replace(editor, '      "Could not download this skill version. Please try again.",', '      t("Could not download this skill version. Please try again."),');
  replaceAll(editor, 'error instanceof Error ? error.message : "Please try again."', 'error instanceof Error ? error.message : t("Please try again.")', 3);
  for (const [before, after, key] of [
    ['description: `Version ${created.version} is now available.`', 'description: t("Version {version} is now available.", { version: created.version })', "Version {version} is now available."],
    ['description: `Version ${version} now uses the selected labels.`', 'description: t("Version {version} now uses the selected labels.", { version })', "Version {version} now uses the selected labels."],
    ['    ? "Downloading…"', '    ? t("Downloading…")', "Downloading…"],
    ['    : `Download v${baseVersion} as ZIP`;', '    : t("Download v{version} as ZIP", { version: baseVersion });', "Download v{version} as ZIP"],
    ['    ? { reason: "Download in progress" }', '    ? { reason: t("Download in progress") }', "Download in progress"],
    ['        <Tooltip label={`Reset name to "${name}"`}>', '        <Tooltip label={t("Reset name to \\"{name}\\"", { name })}>', 'Reset name to "{name}"'],
  ]) allow(context, editor, before, after, [key]);
  replaceAll(editor, "ariaLabel=\"Use skill\"", "ariaLabel={t(\"Use skill\")}", 1);
  replaceAll(editor, "title: \"Install with CLI\"", "title: t(\"Install with CLI\")", 1);
  replaceAll(editor, "text=\"Use skill\"", "text={t(\"Use skill\")}", 1);
  replaceAll(editor, "aria-label=\"Skill name warning\"", "aria-label={t(\"Skill name warning\")}", 1);
  replaceAll(editor, "label=\"Reset skill name\"", "label={t(\"Reset skill name\")}", 1);
  replace(editor, '            Discard draft\n', '            {t("Discard draft")}\n');
  replace(editor, '            Publish\n', '            {t("Publish")}\n');
  replaceAll(editor, "title=\"Discard draft?\"", "title={t(\"Discard draft?\")}", 1);
  replaceAll(editor, "text=\"Unsaved changes will be lost.\"", "text={t(\"Unsaved changes will be lost.\")}", 1);
  replaceAll(editor, "label: \"Discard draft\"", "label: t(\"Discard draft\")", 1);
  replaceAll(editor, "aria-label=\"Upload files\"", "aria-label={t(\"Upload files\")}", 1);
  replaceAll(editor, ">Upload files or folders<", ">{t(\"Upload files or folders\")}<", 1);
  replace(editor, '                        Adding files to draft…\n', '                        {t("Adding files to draft…")}\n');
  replace(editor, '                    Cancel\n', '                    {t("Cancel")}\n');
  replace(editor, 'showErrorToast("Could not add files", error.message, {', 'showErrorToast(t("Could not add files"), error.message, {');
  replaceAll(editor, "label=\"Files\"", "label={t(\"Files\")}", 1);
  replaceAll(editor, "label=\"Usage\"", "label={t(\"Usage\")}", 1);
  replace(editor, '                            ? "Skill tracing is only supported in Langfuse v4."', '                            ? t("Skill tracing is only supported in Langfuse v4.")');
  hook(context, editor, "}) {\n  const labels = useStore(store, (state) => state.labels);");
  replaceAll(editor, ">Labels<", ">{t(\"Labels\")}<", 1);
  replaceAll(editor, ">Tags<", ">{t(\"Tags\")}<", 1);
  hookBefore(context, editor, "  const filePaths = useStore(");
  replace(editor, '            Retry\n', '            {t("Retry")}\n');
  replace(editor, '<div role="status" className="flex items-center gap-2 text-sm">\n          <Loader2 size="base" __rawClassName="animate-spin" /> Loading file…\n        </div>', '<div role="status" className="flex items-center gap-2 text-sm">\n          <Loader2 size="base" __rawClassName="animate-spin" /> {t("Loading file…")}\n        </div>');
  replace(editor, '  }, [content, fileContents.isError, fileContents.error, refetch]);', '  }, [content, fileContents.isError, fileContents.error, refetch, t]);');
  hookBefore(context, editor, "  // The Halo menu trigger cannot show a reason");
  replace(editor, 'title={!props.canEdit ? "You do not have write access" : undefined}', 'title={!props.canEdit ? t("You do not have write access") : undefined}');
  replaceAll(editor, '{props.hasDraft ? "Resume draft" : "Edit"}', '{props.hasDraft ? t("Resume draft") : t("Edit")}', 2);
  hookBefore(context, editor, "  const { isRunning, improveSkill }");
  replace(editor, '    ? { reason: "Halo is still working on another request." }', '    ? { reason: t("Halo is still working on another request.") }');
  replaceAll(editor, "ariaLabel=\"Edit skill\"", "ariaLabel={t(\"Edit skill\")}", 1);
  replace(editor, 'title: props.hasDraft ? "Resume draft" : "Edit manually"', 'title: props.hasDraft ? t("Resume draft") : t("Edit manually")');
  replaceAll(editor, "title: \"Improve with Halo\"", "title: t(\"Improve with Halo\")", 1);
  replaceAll(editor, "tooltip: \"Halo reviews the skill and proposes fixes.\"", "tooltip: t(\"Halo reviews the skill and proposes fixes.\")", 1);
  const createVersion = components + "CreateSkillVersionDialog.tsx";
  hookBefore(context, createVersion, "  const originalName = useStore", "t, rich");
  replace(createVersion, 'title={isFirstVersion ? "Create skill" : "Create new version"}', 'title={isFirstVersion ? t("Create skill") : t("Create new version")}');
  replace(createVersion, 'label: isFirstVersion ? "Create skill" : "Create version"', 'label: isFirstVersion ? t("Create skill") : t("Create version")');
  allow(context, createVersion,
    `              {isFirstVersion ? (
                <>
                  Create <strong>{name}</strong> as a new skill using the
                  current files.
                </>
              ) : (
                <>
                  Commit the current draft of <strong>{name}</strong> as an
                  immutable version.
                </>
              )}`,
    `              {isFirstVersion
                ? rich("Create {name} as a new skill using the current files.", { name: <strong>{name}</strong> })
                : rich("Commit the current draft of {name} as an immutable version.", { name: <strong>{name}</strong> })}`,
    ["Create {name} as a new skill using the current files.", "Commit the current draft of {name} as an immutable version."]);
  replaceAll(createVersion, "title=\"You are duplicating this skill\"", "title={t(\"You are duplicating this skill\")}", 1);
  allow(context, createVersion,
    `                This creates <strong>{name}</strong> as a separate skill,
                starting at version 1. <strong>{originalName}</strong> stays
                unchanged.`,
    `                {rich("This creates {name} as a separate skill, starting at version 1. {originalName} stays unchanged.", {
                  name: <strong>{name}</strong>,
                  originalName: <strong>{originalName}</strong>,
                })}`,
    ["This creates {name} as a separate skill, starting at version 1. {originalName} stays unchanged."]);
  replaceAll(createVersion, ">Version note<", ">{t(\"Version note\")}<", 1);
  allow(context, createVersion,
    `                Describe the changes in this version to make the history easier
                to understand.`,
    '                {t("Describe the changes in this version to make the history easier to understand.")}',
    ["Describe the changes in this version to make the history easier to understand."]);
  replaceAll(createVersion, "placeholder=\"Add version note…\"", "placeholder={t(\"Add version note…\")}", 1);
  replaceAll(createVersion, ">File changes<", ">{t(\"File changes\")}<", 1);

  const importDialog = components + "ImportSkillsDialog.tsx";
  hook(context, importDialog, "}) {\n  const utils = api.useUtils();");
  allow(context, importDialog, '  const reset = () => {', '  const deselectShownLabel = t("Deselect all shown");\n  const reset = () => {', ["Deselect all shown"]);
  const importErrorKeys = [
    "Could not scan this source. Please try again.", "Import failed. Please try again.", "Invalid skill files.",
    "Select at most 10,000 files per import.", "A source can contain at most 100 skills per import.",
    "The selected skill files and ZIPs must total 20 MB or less.", "The expanded skill files must total 20 MB or less.",
    "This directory contains multiple SKILL.md files with different casing.",
    "SKILL.md must have valid YAML frontmatter with a name and description.",
    "Multiple skills in this source have the same name. Give them unique names before importing.",
    "Skill names may only contain lowercase letters, numbers, and single hyphens",
    "File paths must be normalized relative POSIX paths", "Skill files must not contain NUL characters",
    "Skill files must contain well-formed Unicode text", "Skill files must use a supported text file extension",
    "Skill file paths must be unique", "Every skill version must contain a root SKILL.md file",
  ];
  allow(context, importDialog, 'type ImportResult =', `function importErrorMessage(t: (message: string) => string, error: unknown, fallback: string) {
  const message = error instanceof Error ? error.message : error;
  if (typeof message !== "string") return t(fallback);
  switch (message) {
    case "Invalid skill files.": return t("Invalid skill files.");
    case "Select at most 10,000 files per import.": return t("Select at most 10,000 files per import.");
    case "A source can contain at most 100 skills per import.": return t("A source can contain at most 100 skills per import.");
    case "The selected skill files and ZIPs must total 20 MB or less.": return t("The selected skill files and ZIPs must total 20 MB or less.");
    case "The expanded skill files must total 20 MB or less.": return t("The expanded skill files must total 20 MB or less.");
    case "This directory contains multiple SKILL.md files with different casing.": return t("This directory contains multiple SKILL.md files with different casing.");
    case "SKILL.md must have valid YAML frontmatter with a name and description.": return t("SKILL.md must have valid YAML frontmatter with a name and description.");
    case "Multiple skills in this source have the same name. Give them unique names before importing.": return t("Multiple skills in this source have the same name. Give them unique names before importing.");
    case "Skill names may only contain lowercase letters, numbers, and single hyphens": return t("Skill names may only contain lowercase letters, numbers, and single hyphens");
    case "File paths must be normalized relative POSIX paths": return t("File paths must be normalized relative POSIX paths");
    case "Skill files must not contain NUL characters": return t("Skill files must not contain NUL characters");
    case "Skill files must contain well-formed Unicode text": return t("Skill files must contain well-formed Unicode text");
    case "Skill files must use a supported text file extension": return t("Skill files must use a supported text file extension");
    case "Skill file paths must be unique": return t("Skill file paths must be unique");
    case "Every skill version must contain a root SKILL.md file": return t("Every skill version must contain a root SKILL.md file");
    default: return message;
  }
}

type ImportResult =`, importErrorKeys.slice(2));
  replace(importDialog,
    `        error instanceof Error
          ? error.message
          : "Could not scan this source. Please try again.",`,
    '        importErrorMessage(t, error, "Could not scan this source. Please try again."),');
  replace(importDialog,
    `                error instanceof Error
                  ? error.message
                  : "Import failed. Please try again.",`,
    '                importErrorMessage(t, error, "Import failed. Please try again."),');
  allow(context, importDialog,
    '          title: `Imported ${importedCount} ${importedCount === 1 ? "skill" : "skills"}`,',
    '          title: importedCount === 1 ? t("Imported {count} skill", { count: importedCount }) : t("Imported {count} skills", { count: importedCount }),',
    ["Imported {count} skill", "Imported {count} skills"]);
  replaceAll(importDialog, "description: \"The imported copies are available in your skills list.\"", "description: t(\"The imported copies are available in your skills list.\")", 1);
  replaceAll(importDialog, "title=\"Import skills\"", "title={t(\"Import skills\")}", 1);
  allow(context, importDialog,
    '                    label: `Import ${selectedSkills.length} ${selectedSkills.length === 1 ? "skill" : "skills"}`,',
    '                    label: selectedSkills.length === 1 ? t("Import {count} skill", { count: selectedSkills.length }) : t("Import {count} skills", { count: selectedSkills.length }),',
    ["Import {count} skill", "Import {count} skills"]);
  replaceAll(importDialog, "aria-label=\"Import method\"", "aria-label={t(\"Import method\")}", 1);
  replaceAll(importDialog, "label=\"Upload\"", "label={t(\"Upload\")}", 1);
  replace(importDialog, '                        No SKILL.md files found in this source.\n', '                        {t("No SKILL.md files found in this source.")}\n');
  replaceAll(importDialog, "aria-label=\"Search skills\"", "aria-label={t(\"Search skills\")}", 1);
  replaceAll(importDialog, "placeholder=\"Search skills by name, description, or path\"", "placeholder={t(\"Search skills by name, description, or path\")}", 1);
  allow(context, importDialog,
    `                            {searchTerm ? \`${"${visibleSkills.length}"} of \` : ""}
                            {skills.length}{" "}
                            {skills.length === 1 ? "skill" : "skills"}{" "}
                            {searchTerm ? "shown" : "found"}
                            {" · "}
                            {selectedSkills.length} selected`,
    `                            {searchTerm
                              ? t("{visible} of {total} skills shown · {selected} selected", { visible: visibleSkills.length, total: skills.length, selected: selectedSkills.length })
                              : skills.length === 1
                                ? t("{count} skill found · {selected} selected", { count: skills.length, selected: selectedSkills.length })
                                : t("{count} skills found · {selected} selected", { count: skills.length, selected: selectedSkills.length })}`,
    ["{visible} of {total} skills shown · {selected} selected", "{count} skill found · {selected} selected", "{count} skills found · {selected} selected"]);
  allow(context, importDialog,
    'text={`${allVisibleSelected ? "Deselect all" : "Select all"}${searchTerm ? " shown" : ""}`}',
    'text={allVisibleSelected ? (searchTerm ? t("Deselect all shown") : t("Deselect all")) : (searchTerm ? t("Select all shown") : t("Select all"))}',
    ["Deselect all shown", "Deselect all", "Select all shown", "Select all"]);
  replace(importDialog, 'searchTerm ? t("Deselect all shown")', 'searchTerm ? deselectShownLabel');
  replace(importDialog, '                            No skills match your search.\n', '                            {t("No skills match your search.")}\n');
  replace(importDialog, '                              skill.error ||', '                              (skill.error ? importErrorMessage(t, skill.error, "Invalid skill files.") : null) ||');
  replace(importDialog, '                              ? "New version"\n                              : "Already up to date";', '                              ? t("New version")\n                              : t("Already up to date");');
  replace(importDialog, '                                            : "Import"', '                                            : t("Import")');
  allow(context, importDialog,
    'text={`${skill.files.length} ${skill.files.length === 1 ? "file" : "files"}`}',
    'text={skill.files.length === 1 ? t("{count} file", { count: skill.files.length }) : t("{count} files", { count: skill.files.length })}',
    ["{count} file", "{count} files"]);
  replace(importDialog,
    '                                        ? "Files differ from the latest saved version. Import to create a new version."\n                                        : "Files match the latest saved version."}',
    '                                        ? t("Files differ from the latest saved version. Import to create a new version.")\n                                        : t("Files match the latest saved version.")}');
  allow(context, importDialog, '                                      Imported as v{result.version}', '                                      {t("Imported as v{version}", { version: result.version })}', ["Imported as v{version}"]);
  allow(context, importDialog,
    `                          Skills with an existing name will get a new version.
                          Production labels stay unchanged.`,
    '                          {t("Skills with an existing name will get a new version. Production labels stay unchanged.")}',
    ["Skills with an existing name will get a new version. Production labels stay unchanged."]);

  const localSource = components + "LocalSkillImportSource.tsx";
  hook(context, localSource, "}: SkillImportSourceProps) {");
  replace(localSource,
    '        Drop files, folders, or ZIPs containing SKILL.md and supporting files.',
    '        {t("Drop files, folders, or ZIPs containing SKILL.md and supporting files.")}');
  replace(localSource, '{busy ? <p role="status">Scanning local files for skills…</p> : null}', '{busy ? <p role="status">{t("Scanning local files for skills…")}</p> : null}');

  const cliSetup = components + "CliSetupAccordion.tsx";
  hookBefore(context, cliSetup, "  return (");
  replaceAll(cliSetup, ">First-time CLI setup<", ">{t(\"First-time CLI setup\")}<", 1);
  replace(cliSetup,
    '              Requires Node.js 20+. Run in your project directory.',
    '              {t("Requires Node.js 20+. Run in your project directory.")}');
  allow(context, cliSetup,
    `              Replace the placeholders with your project’s API keys. These
              settings apply to your current terminal session.`,
    '              {t("Replace the placeholders with your project’s API keys. These settings apply to your current terminal session.")}',
    ["Replace the placeholders with your project’s API keys. These settings apply to your current terminal session."]);
  replaceAll(cliSetup, "text=\"Get project API keys\"", "text={t(\"Get project API keys\")}", 1);
  replace(cliSetup,
    '              If LANGFUSE_BASE_URL is already set, use the same host.',
    '              {t("If LANGFUSE_BASE_URL is already set, use the same host.")}');

  const cliImport = components + "CliSkillImportInstructions.tsx";
  hook(context, cliImport, "}) {\n  const id = useId();");
  allow(context, cliImport,
    `        Choose what to import, then let your coding agent handle setup or run
        the command yourself.`,
    '        {t("Choose what to import, then let your coding agent handle setup or run the command yourself.")}',
    ["Choose what to import, then let your coding agent handle setup or run the command yourself."]);
  replace(cliImport, '              Configure import command\n', '              {t("Configure import command")}\n');
  replaceAll(cliImport, "aria-label=\"Import scope\"", "aria-label={t(\"Import scope\")}", 1);
  replaceAll(cliImport, "label=\"All skills\"", "label={t(\"All skills\")}", 1);
  replaceAll(cliImport, "label=\"Single skill\"", "label={t(\"Single skill\")}", 1);
  replace(cliImport, '{scope === "all" ? "Skills directory" : "Skill folder"}', '{scope === "all" ? t("Skills directory") : t("Skill folder")}');
  replace(cliImport,
    '            Enter a folder path to generate the import command.',
    '            {t("Enter a folder path to generate the import command.")}');
  replaceAll(cliImport, ">Updating later<", ">{t(\"Updating later\")}<", 1);
  allow(context, cliImport,
    `                Run the same import command after editing your local skills. The
                name in SKILL.md identifies each skill in Langfuse. Changed
                files publish a new version; new names create new skills.`,
    '                {t("Run the same import command after editing your local skills. The name in SKILL.md identifies each skill in Langfuse. Changed files publish a new version; new names create new skills.")}',
    ["Run the same import command after editing your local skills. The name in SKILL.md identifies each skill in Langfuse. Changed files publish a new version; new names create new skills."]);

  const agentPanel = components + "CopyAgentPromptPanel.tsx";
  hookBefore(context, agentPanel, "  return (");
  replaceAll(agentPanel, ">Set up with your coding agent<", ">{t(\"Set up with your coding agent\")}<", 1);
  allow(context, agentPanel,
    `          Copy this prompt into Claude, Cursor, Copilot, or another coding
          agent.`,
    '          {t("Copy this prompt into Claude, Cursor, Copilot, or another coding agent.")}',
    ["Copy this prompt into Claude, Cursor, Copilot, or another coding agent."]);
  replaceAll(agentPanel, "aria-label=\"Setup prompt\"", "aria-label={t(\"Setup prompt\")}", 1);
  replaceAll(agentPanel, "label=\"Setup prompt\"", "label={t(\"Setup prompt\")}", 1);
  replace(agentPanel, '          Or run in your project directory:', '          {t("Or run in your project directory:")}');

  const installDialog = components + "InstallSkillDialog.tsx";
  hook(context, installDialog, "}: InstallSkillDialogProps) {", "t, rich");
  replaceAll(installDialog, "title=\"Install in your project\"", "title={t(\"Install in your project\")}", 1);
  allow(context, installDialog,
    `          Choose what to install, then let your coding agent handle setup or run
          the command yourself.`,
    '          {t("Choose what to install, then let your coding agent handle setup or run the command yourself.")}',
    ["Choose what to install, then let your coding agent handle setup or run the command yourself."]);
  replace(installDialog, '<p className="text-muted-foreground">Loading installation options…</p>', '<p className="text-muted-foreground">{t("Loading installation options…")}</p>');
  replaceAll(installDialog, ">Could not load installation options.<", ">{t(\"Could not load installation options.\")}<", 1);
  replaceAll(installDialog, "text=\"Try again\"", "text={t(\"Try again\")}", 1);
  replaceAll(installDialog, ">Updating later<", ">{t(\"Updating later\")}<", 1);
  allow(context, installDialog,
    `                  Commit <code>langfuse-skills-lock.json</code> to share your
                  selection. Updates follow labels; pinned versions stay fixed.`,
    `                  {rich("Commit {lockFile} to share your selection. Updates follow labels; pinned versions stay fixed.", {
                    lockFile: <code>langfuse-skills-lock.json</code>,
                  })}`,
    ["Commit {lockFile} to share your selection. Updates follow labels; pinned versions stay fixed."]);

  const installOptions = components + "SkillInstallationOptions.tsx";
  hook(context, installOptions, "}: SkillInstallationOptionsProps) {");
  replaceAll(installOptions, '"Select a valid skill name."', 't("Select a valid skill name.")', 1);
  replaceAll(installOptions, '"No skills available in this project."', 't("No skills available in this project.")', 2);
  replaceAll(installOptions, '"Enter a tag to generate the install command."', 't("Enter a tag to generate the install command.")', 1);
  replaceAll(installOptions, '"Enter a positive whole-number version."', 't("Enter a positive whole-number version.")', 1);
  replace(installOptions, '              Configure install command\n', '              {t("Configure install command")}\n');
  replaceAll(installOptions, "aria-label=\"Install by\"", "aria-label={t(\"Install by\")}", 1);
  replaceAll(installOptions, "label=\"All\"", "label={t(\"All\")}", 1);
  replaceAll(installOptions, "label=\"Name\"", "label={t(\"Name\")}", 1);
  replaceAll(installOptions, "label=\"Tag\"", "label={t(\"Tag\")}", 1);
  replaceAll(installOptions, "label=\"Skill name\"", "label={t(\"Skill name\")}", 1);
  replaceAll(installOptions, "label=\"Skill tag\"", "label={t(\"Skill tag\")}", 1);
  replace(installOptions, '                              Skill tag\n', '                              {t("Skill tag")}\n');
  replaceAll(installOptions, "aria-label=\"Version selection\"", "aria-label={t(\"Version selection\")}", 1);
  replaceAll(installOptions, "label=\"Version\"", "label={t(\"Version\")}", 1);
  replaceAll(installOptions, "label=\"Label\"", "label={t(\"Label\")}", 1);
  replace(installOptions, '                          Skill version\n', '                          {t("Skill version")}\n');
  replaceAll(installOptions, "label=\"Version label\"", "label={t(\"Version label\")}", 1);
  replaceAll(installOptions, "label=\"Install to\"", "label={t(\"Install to\")}", 1);
  replaceAll(installOptions, "label: \"Default\"", "label: t(\"Default\")", 1);

  const cliSelector = components + "SkillCliSelector.tsx";
  hook(context, cliSelector, "}: SkillCliSelectorProps) {");
  allow(context, cliSelector,
    `                ? \`Select \${label.toLowerCase()}\`
                : "No skills available"`,
    '                ? t("Select {label}", { label: label.toLowerCase() })\n                : t("No skills available")',
    ["Select {label}", "No skills available"]);

  const metadata = components + "SkillMetadataSelect.tsx";
  hook(context, metadata, "  const editableLabels = value.filter((label) => label !== SKILL_LATEST_LABEL);");
  replace(metadata, '    if (isPromotingToProduction) return "Save and promote to production";', '    if (isPromotingToProduction) return t("Save and promote to production");');
  replace(metadata, '    if (isDemotingFromProduction) return "Save and remove from production";', '    if (isDemotingFromProduction) return t("Save and remove from production");');
  replace(metadata, '    return "Save labels";', '    return t("Save labels");');
  replace(metadata, '  }, [isPromotingToProduction, isDemotingFromProduction]);', '  }, [isPromotingToProduction, isDemotingFromProduction, t]);');
  replaceAll(metadata, ">Skill labels<", ">{t(\"Skill labels\")}<", 1);
  replace(metadata, '            Use labels to identify deployment targets for this version.', '            {t("Use labels to identify deployment targets for this version.")}');
  replace(metadata, '              Promote to production?\n', '              {t("Promote to production?")}\n');
  replace(metadata, '              Custom labels\n', '              {t("Custom labels")}\n');
  replaceAll(metadata, "placeholder=\"Search or create label…\"", "placeholder={t(\"Search or create label…\")}", 1);
  replace(metadata, '<EmptyOptions copy="No matching labels" />', '<EmptyOptions copy={t("No matching labels")} />');
  replaceAll(metadata, "aria-label=\"Labels\"", "aria-label={t(\"Labels\")}", 1);
  replaceAll(metadata, "title=\"Add skill label\"", "title={t(\"Add skill label\")}", 1);
  hook(context, metadata, "  const [pendingTags, setPendingTags] = useState(value);");
  replaceAll(metadata, ">Skill tags<", ">{t(\"Skill tags\")}<", 1);
  replaceAll(metadata, "placeholder=\"Search or create tag…\"", "placeholder={t(\"Search or create tag…\")}", 1);
  replace(metadata, '<EmptyOptions copy="No available tags" />', '<EmptyOptions copy={t("No available tags")} />');
  replace(metadata, '            Save tags\n', '            {t("Save tags")}\n');
  replaceAll(metadata, "aria-label=\"Tags\"", "aria-label={t(\"Tags\")}", 1);
  hook(context, metadata, "  onCreate: () => void;\n}) {");
  replace(metadata, '      Create new: “{value}”', '      {t("Create new: “{value}”", { value })}');

  const fileView = components + "SkillFileView.tsx";
  hookBefore(context, fileView, "  const [formatted, setFormatted]");
  replace(fileView, 'text={mode.kind === "draft" ? "Editing draft" : "Viewing"}', 'text={mode.kind === "draft" ? t("Editing draft") : t("Viewing")}');
  replaceAll(fileView, "aria-label=\"File display\"", "aria-label={t(\"File display\")}", 1);
  replaceAll(fileView, "label=\"Formatted\"", "label={t(\"Formatted\")}", 1);
  replaceAll(fileView, "label=\"Raw\"", "label={t(\"Raw\")}", 1);

  const filePreview = components + "SkillFilePreview.tsx";
  hookBefore(context, filePreview, "  if (content.length === 0) {");
  replaceAll(filePreview, ">This file is empty.<", ">{t(\"This file is empty.\")}<", 1);
  hookBefore(context, filePreview, "  const handleFileLinkEvent");
  replace(filePreview,
    '          Could not read the skill front matter. Showing the original source.',
    '          {t("Could not read the skill front matter. Showing the original source.")}');
  replaceAll(filePreview, "aria-label=\"Skill front matter\"", "aria-label={t(\"Skill front matter\")}", 1);

  const fileExplorer = components + "SkillFileExplorer.tsx";
  allow(context, fileExplorer, 'type PendingEntry = {', `function fileValidationMessage(t: (message: string) => string, message: unknown) {
  if (typeof message !== "string") return t("Invalid file name");
  switch (message) {
    case "File paths must be normalized relative POSIX paths": return t("File paths must be normalized relative POSIX paths");
    case "Skill files must not contain NUL characters": return t("Skill files must not contain NUL characters");
    case "Skill files must contain well-formed Unicode text": return t("Skill files must contain well-formed Unicode text");
    case "Skill files must use a supported text file extension": return t("Skill files must use a supported text file extension");
    default: return message;
  }
}

type PendingEntry = {`, ["Invalid file name", "File paths must be normalized relative POSIX paths", "Skill files must not contain NUL characters", "Skill files must contain well-formed Unicode text", "Skill files must use a supported text file extension"]);
  hookBefore(context, fileExplorer, "  const filePaths = useStore(");
  allow(context, fileExplorer, '        `Could not move ${isFolder ? "folder" : "file"}`,', '        isFolder ? t("Could not move folder") : t("Could not move file"),', ["Could not move folder", "Could not move file"]);
  replace(fileExplorer, '        "The destination conflicts with an existing file or folder, or the move is invalid.",', '        t("The destination conflicts with an existing file or folder, or the move is invalid."),');
  replace(fileExplorer, '        : "Use a relative file path, such as docs/readme.md.";', '        : t("Use a relative file path, such as docs/readme.md.");');
  allow(context, fileExplorer, '        `Invalid ${pendingEntry.kind} name`,', '        pendingEntry.kind === "folder" ? t("Invalid folder name") : t("Invalid file name"),', ["Invalid folder name", "Invalid file name"]);
  replace(fileExplorer, '          ? "Use a single normalized path segment."\n          : validationMessage,', '          ? t("Use a single normalized path segment.")\n          : fileValidationMessage(t, validationMessage),');
  allow(context, fileExplorer, '        `${pendingEntry.kind === "folder" ? "Folder" : "File"} already exists`,', '        pendingEntry.kind === "folder" ? t("Folder already exists") : t("File already exists"),', ["Folder already exists", "File already exists"]);
  replace(fileExplorer, '    const label = pendingEntry.kind === "folder" ? "folder" : "file";', '    const label = pendingEntry.kind === "folder" ? t("folder") : t("file");');
  allow(context, fileExplorer,
    'aria-label={`New ${label} name${parentPath ? ` in ${parentPath}` : ""}`}',
    'aria-label={parentPath ? t("New {label} name in {path}", { label, path: parentPath }) : t("New {label} name", { label })}',
    ["New {label} name in {path}", "New {label} name"]);
  allow(context, fileExplorer, 'aria-label={`Create new ${label}`}', 'aria-label={t("Create new {label}", { label })}', ["Create new {label}"]);
  allow(context, fileExplorer, 'aria-label={`Cancel new ${label}`}', 'aria-label={t("Cancel new {label}", { label })}', ["Cancel new {label}"]);
  replaceAll(fileExplorer, "aria-label=\"Skill files\"", "aria-label={t(\"Skill files\")}", 1);
  replaceAll(fileExplorer, "aria-label=\"Root folder\"", "aria-label={t(\"Root folder\")}", 1);
  replaceAll(fileExplorer, "title=\"Drop a file here to move it to the root\"", "title={t(\"Drop a file here to move it to the root\")}", 1);
  replace(fileExplorer, '<FolderOpen size="base" /> Files', '<FolderOpen size="base" /> {t("Files")}');
  replaceAll(fileExplorer, "label=\"Upload files or folders\"", "label={t(\"Upload files or folders\")}", 1);
  replaceAll(fileExplorer, "title=\"New file\"", "title={t(\"New file\")}", 1);
  replaceAll(fileExplorer, "aria-label=\"New file\"", "aria-label={t(\"New file\")}", 1);
  replaceAll(fileExplorer, "title=\"New folder\"", "title={t(\"New folder\")}", 1);
  replaceAll(fileExplorer, "aria-label=\"New folder\"", "aria-label={t(\"New folder\")}", 1);
  replace(fileExplorer, '              Adding files to draft…\n', '              {t("Adding files to draft…")}\n');
  hook(context, fileExplorer, "}) {\n  const changeStatusId = useId();");
  replace(fileExplorer, '            Deleted file\n', '            {t("Deleted file")}\n');
  allow(context, fileExplorer, '  const indicator = changeStatus ? fileChangeIndicators[changeStatus] : null;', `  const indicator = changeStatus ? fileChangeIndicators[changeStatus] : null;
  const indicatorLabel = changeStatus === "new" ? t("New file") : changeStatus === "edited" ? t("Edited file") : changeStatus === "pending" ? t("Checking for changes") : null;`, ["New file", "Edited file", "Checking for changes"]);
  replace(fileExplorer, '    label: "New file",\n', '');
  replace(fileExplorer, '    label: "Edited file",\n', '');
  replace(fileExplorer, '    label: "Checking for changes",\n', '');
  replaceAll(fileExplorer, 'indicator.label', 'indicatorLabel', 3);
  allow(context, fileExplorer, 'aria-label={`${deleted ? "Restore" : "Delete"} ${path}`}', 'aria-label={deleted ? t("Restore {path}", { path }) : t("Delete {path}", { path })}', ["Restore {path}", "Delete {path}"]);
  replace(fileExplorer, 'title={deleted ? "Restore file" : "Delete file"}', 'title={deleted ? t("Restore file") : t("Delete file")}');
  hookBefore(context, fileExplorer, "  return (\n    <SkillFolderDropTarget path={path}");
  allow(context, fileExplorer, 'aria-label={`Delete folder ${path}`}', 'aria-label={t("Delete folder {path}", { path })}', ["Delete folder {path}"]);

  const draftChanges = components + "SkillDraftChanges.tsx";
  hookBefore(context, draftChanges, "  const [selectedPath, setSelectedPath]");
  replace(draftChanges, '        Loading base version…\n', '        {t("Loading base version…")}\n');
  replaceAll(draftChanges, "emptyMessage=\"No file changes in this draft.\"", "emptyMessage={t(\"No file changes in this draft.\")}", 1);
  allow(context, draftChanges, 'oldLabel={hasBaseVersion ? `Version ${version}` : "New skill"}', 'oldLabel={hasBaseVersion ? t("Version {version}", { version }) : t("New skill")}', ["Version {version}", "New skill"]);
  replace(draftChanges, 'newLabel="Draft"', 'newLabel={t("Draft")}');

  const comparison = components + "SkillVersionComparisonController.tsx";
  hookBefore(context, comparison, "  const [before, setBefore]");
  allow(context, comparison, '      label: `Version ${version}`,', '      label: t("Version {version}", { version }),', ["Version {version}"]);
  replace(comparison, '          Select two different versions to compare.\n', '          {t("Select two different versions to compare.")}\n');
  replaceAll(comparison, "title=\"Compare skill versions\"", "title={t(\"Compare skill versions\")}", 1);
  replace(comparison, '          Compare saved versions or your unsaved local draft.', '          {t("Compare saved versions or your unsaved local draft.")}');
  replaceAll(comparison, ">From<", ">{t(\"From\")}<", 1);
  replaceAll(comparison, "aria-label=\"From version\"", "aria-label={t(\"From version\")}", 1);
  replaceAll(comparison, "placeholder=\"Select version\"", "placeholder={t(\"Select version\")}", 2);
  replaceAll(comparison, ">To<", ">{t(\"To\")}<", 1);
  replaceAll(comparison, "aria-label=\"To version\"", "aria-label={t(\"To version\")}", 1);
  replaceAll(comparison, "label: \"Local draft\"", "label: t(\"Local draft\")", 1);
  replace(comparison, '                Could not load older versions. Please try again.', '                {t("Could not load older versions. Please try again.")}');
  replaceAll(comparison, "text=\"Load older versions\"", "text={t(\"Load older versions\")}", 1);
  hookBefore(context, comparison, "  const [selectedPath, setSelectedPath]");
  replace(comparison, '        Loading versions…\n', '        {t("Loading versions…")}\n');
  replaceAll(comparison, "emptyMessage=\"No file changes between these versions.\"", "emptyMessage={t(\"No file changes between these versions.\")}", 1);
  allow(context, comparison, 'oldLabel={`Version ${before}`}', 'oldLabel={t("Version {version}", { version: before })}', ["Version {version}"]);
  allow(context, comparison, 'newLabel={`Version ${after}`}', 'newLabel={t("Version {version}", { version: after })}', ["Version {version}"]);

  const history = components + "SkillVersionHistory.tsx";
  hookBefore(context, history, "  const [isCollapsed, setIsCollapsed]", "t, formatDate");
  replaceAll(history, ">Versions<", ">{t(\"Versions\")}<", 1);
  replace(history, '            isCollapsed ? "Expand version history" : "Collapse version history"', '            isCollapsed ? t("Expand version history") : t("Collapse version history")');
  replaceAll(history, "aria-label=\"Open local draft\"", "aria-label={t(\"Open local draft\")}", 1);
  replaceAll(history, "text=\"Draft\"", "text={t(\"Draft\")}", 1);
  replaceAll(history, "text=\"Unreleased local changes\"", "text={t(\"Unreleased local changes\")}", 1);
  allow(context, history, 'label={`Compare local draft with version ${props.selectedVersion}`}', 'label={t("Compare local draft with version {version}", { version: props.selectedVersion })}', ["Compare local draft with version {version}"]);
  replaceAll(history, "title=\"Compare local draft\"", "title={t(\"Compare local draft\")}", 1);
  allow(context, history, 'aria-label={`Open version ${version}`}', 'aria-label={t("Open version {version}", { version })}', ["Open version {version}"]);
  allow(context, history, 'text={`# ${version}`}', 'text={t("# {version}", { version })}', ["# {version}"]);
  allow(context, history, 'title={`Created ${createdAt.toLocaleString()}`}', 'title={t("Created {date}", { date: formatDate(createdAt, { year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" }) })}', ["Created {date}"]);
  allow(context, history, '                            {createdAt.toLocaleString()} by{" "}', '                            {formatDate(createdAt, { year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" })} {t("by")}{" "}', ["by"]);
  allow(context, history,
    `                                      props.isDraft
                                        ? \`Compare version \${version} with local draft\`
                                        : \`Compare version \${version} with selected version \${props.selectedVersion}\``,
    `                                      props.isDraft
                                        ? t("Compare version {version} with local draft", { version })
                                        : t("Compare version {version} with selected version {selectedVersion}", { version, selectedVersion: props.selectedVersion })`,
    ["Compare version {version} with local draft", "Compare version {version} with selected version {selectedVersion}"]);
  replace(history,
    `                                      props.isDraft
                                        ? "Compare with local draft"
                                        : "Compare with selected version"`,
    `                                      props.isDraft
                                        ? t("Compare with local draft")
                                        : t("Compare with selected version")`);
  replace(history, '                  Could not load older versions. Please try again.', '                  {t("Could not load older versions. Please try again.")}');
  replace(history, '                Load older versions\n', '                {t("Load older versions")}\n');

  const fileChanges = components + "SkillFileChanges.tsx";
  hookBefore(context, fileChanges, "  const changedCount", "t, enumLabel");
  allow(context, fileChanges, '        {changedCount} changed {changedCount === 1 ? "file" : "files"}', '        {changedCount === 1 ? t("{count} changed file", { count: changedCount }) : t("{count} changed files", { count: changedCount })}', ["{count} changed file", "{count} changed files"]);
  replaceAll(fileChanges, "aria-label=\"Compared files\"", "aria-label={t(\"Compared files\")}", 1);
  allow(context, fileChanges, '                text={file.status}', '                text={enumLabel(file.status, { Added: "Added", Modified: "Modified", Removed: "Removed", Unchanged: "Unchanged" })}', ["Added", "Modified", "Removed", "Unchanged"]);
  allow(context, fileChanges, 'aria-label={`Changes to ${selectedFile.path}`}', 'aria-label={t("Changes to {path}", { path: selectedFile.path })}', ["Changes to {path}"]);
  allow(context, fileChanges, '                {selectedFile.path} · {selectedFile.status}', '                {selectedFile.path} · {enumLabel(selectedFile.status, { Added: "Added", Modified: "Modified", Removed: "Removed", Unchanged: "Unchanged" })}', ["Added", "Modified", "Removed", "Unchanged"]);
  replace(fileChanges, '                  This file is unchanged.\n', '                  {t("This file is unchanged.")}\n');

  const fileDiff = components + "SkillFileDiff.tsx";
  hookBefore(context, fileDiff, "  const oldHash");
  replace(fileDiff, '        Loading file contents…\n', '        {t("Loading file contents…")}\n');
  allow(context, fileDiff, '        An empty file was {oldFile ? "removed" : "added"}.', '        {oldFile ? t("An empty file was removed.") : t("An empty file was added.")}', ["An empty file was removed.", "An empty file was added."]);
  allow(context, fileDiff, '      oldLabel={`${oldLabel}${oldFile ? "" : " · File absent"}`}', '      oldLabel={oldFile ? oldLabel : t("{label} · File absent", { label: oldLabel })}', ["{label} · File absent"]);
  allow(context, fileDiff, '      newLabel={`${newLabel}${newFile ? "" : " · File absent"}`}', '      newLabel={newFile ? newLabel : t("{label} · File absent", { label: newLabel })}', ["{label} · File absent"]);

  const comparisonError = components + "SkillComparisonError.tsx";
  hook(context, comparisonError, "export function SkillComparisonError({ retry }: { retry: () => void }) {");
  replaceAll(comparisonError, ">Could not load the comparison. Please try again.<", ">{t(\"Could not load the comparison. Please try again.\")}<", 1);
  replaceAll(comparisonError, "text=\"Retry\"", "text={t(\"Retry\")}", 1);

  const analytics = components + "SkillAnalytics.tsx";
  hook(context, analytics, "}: SkillAnalyticsProps & { timeRange: TimeRange }) {", "t, formatNumber");
  replaceAll(analytics, "label=\"Refresh metrics\"", "label={t(\"Refresh metrics\")}", 1);
  replaceAll(analytics, "title=\"Refresh metrics\"", "title={t(\"Refresh metrics\")}", 1);
  allow(context, analytics, 'message={`Could not load some metrics: ${error.message}. Use Refresh metrics to retry.`}', 'message={t("Could not load some metrics: {error}. Use Refresh metrics to retry.", { error: error.message })}', ["Could not load some metrics: {error}. Use Refresh metrics to retry."]);
  replaceAll(analytics, "label=\"Available\"", "label={t(\"Available\")}", 1);
  replaceAll(analytics, "description=\"Observations offering this skill version\"", "description={t(\"Observations offering this skill version\")}", 1);
  replaceAll(analytics, "label=\"Loaded\"", "label={t(\"Loaded\")}", 1);
  replaceAll(analytics, "description=\"Observations loading one or more files\"", "description={t(\"Observations loading one or more files\")}", 1);
  replaceAll(analytics, ">File usage<", ">{t(\"File usage\")}<", 1);
  replaceAll(analytics, "header: \"File\"", "header: t(\"File\")", 1);
  replaceAll(analytics, "label: \"Filter observations by this file\"", "label: t(\"Filter observations by this file\")", 1);
  replaceAll(analytics, "header: \"Loads\"", "header: t(\"Loads\")", 1);
  replace(analytics, '                  formatter: formatCount,', '                  formatter: (value) => formatNumber(value, { maximumFractionDigits: 0 }),');
  hookBefore(context, analytics, "  const displayValue", "formatNumber");
  replace(analytics, '  const displayValue = value === null ? "—" : formatCount(value);', '  const displayValue = value === null ? "—" : formatNumber(value, { maximumFractionDigits: 0 });');
  replace(analytics, '\nfunction formatCount(value: number) {\n  return value.toLocaleString(undefined, { maximumFractionDigits: 0 });\n}\n', '\n');

  const linkedTraces = components + "SkillLinkedTraces.tsx";
  hookBefore(context, linkedTraces, "  const [usage, setUsage]");
  replaceAll(linkedTraces, ">Observations<", ">{t(\"Observations\")}<", 1);
  replaceAll(linkedTraces, "label=\"File\"", "label={t(\"File\")}", 1);
  allow(context, linkedTraces, 'aria-label={`Clear file filter: ${fileFilter.path}`}', 'aria-label={t("Clear file filter: {path}", { path: fileFilter.path })}', ["Clear file filter: {path}"]);
  replaceAll(linkedTraces, "aria-label=\"Skill usage filter\"", "aria-label={t(\"Skill usage filter\")}", 1);
  replaceAll(linkedTraces, "label=\"Any\"", "label={t(\"Any\")}", 1);
  replaceAll(linkedTraces, "tooltip=\"Observations where this skill was available or loaded\"", "tooltip={t(\"Observations where this skill was available or loaded\")}", 1);
  replaceAll(linkedTraces, "label=\"Available\"", "label={t(\"Available\")}", 1);
  replaceAll(linkedTraces, "tooltip=\"Observations offering this skill\"", "tooltip={t(\"Observations offering this skill\")}", 1);
  replaceAll(linkedTraces, "label=\"Loaded\"", "label={t(\"Loaded\")}", 1);
  replaceAll(linkedTraces, "tooltip=\"Observations loading one or more skill files\"", "tooltip={t(\"Observations loading one or more skill files\")}", 1);

  const usage = components + "SkillUsage.tsx";
  hookBefore(context, usage, "  const [dismissed, setDismissed]");
  replaceAll(usage, "label: \"Quick Start\"", "label: t(\"Quick Start\")", 1);
  replaceAll(usage, "label: \"Documentation ↗\"", "label: t(\"Documentation ↗\")", 1);
  replace(usage, '                    No traces linked to this skill in the last 14 days', '                    {t("No traces linked to this skill in the last 14 days")}');
  allow(context, usage,
    `                    Trace your agent&apos;s model and skill-loading tool calls
                    to see which skill versions were available and which files
                    it loaded. Installing a skill alone does not record usage.`,
    '                    {t("Trace your agent\'s model and skill-loading tool calls to see which skill versions were available and which files it loaded. Installing a skill alone does not record usage.")}',
    ["Trace your agent's model and skill-loading tool calls to see which skill versions were available and which files it loaded. Installing a skill alone does not record usage."]);

  const traceDialog = components + "TraceSkillDialog.tsx";
  hook(context, traceDialog, "}) {\n  const name = JSON.stringify(skill.name);");
  replaceAll(traceDialog, "title=\"Quick Start\"", "title={t(\"Quick Start\")}", 1);
  replaceAll(traceDialog, "aria-label=\"Tracing integration\"", "aria-label={t(\"Tracing integration\")}", 1);
}
