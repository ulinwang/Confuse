export const coverage = {
  pending: false,
  status: "complete-awaiting-m24-rebase",
  notes: "All three Skill routes, list/create/import/draft, editor/files, versions/compare, usage/analytics, linked traces and installation dialogs are instrumented. Dynamic fallback is limited to two import error messages; diff enums are finite. Shared schema and internal error strings remain source-identical and are translated only at the reviewed presentation boundary.",
  dynamicKeys: [
    {
      domain: "skills",
      expression: "fallback",
      keys: ["Could not scan this source. Please try again.", "Import failed. Please try again."],
    },
  ],
  reviewedIgnores: [
    { file: "packages/shared/src/features/skills/types.ts", text: "File paths must be normalized relative POSIX paths", reason: "server-value" },
    { file: "packages/shared/src/features/skills/types.ts", text: "Skill files must not contain NUL characters", reason: "server-value" },
    { file: "packages/shared/src/features/skills/types.ts", text: "Skill files must contain well-formed Unicode text", reason: "server-value" },
    { file: "packages/shared/src/features/skills/types.ts", text: "Skill file paths must be unique", reason: "server-value" },
    { file: "packages/shared/src/features/skills/types.ts", text: "Every skill version must contain a root SKILL.md file", reason: "server-value" },
    { file: "packages/shared/src/features/skills/types.ts", text: "Specify either version or label, not both", reason: "server-value" },
    { file: "packages/shared/src/features/skills/types.ts", text: "`The '${SKILL_LATEST_LABEL}' label is managed by Langfuse`", reason: "server-value" },
    { file: "features/skills/utils/archive-import.ts", text: "Invalid skill files.", reason: "server-value" },
    { file: "features/skills/components/SkillInstallationOptions.tsx", text: "my-tag", kind: "attribute:placeholder", reason: "technical-value" },
    { file: "features/skills/components/SkillInstallationOptions.tsx", text: "Cursor", kind: "property:label", reason: "technical-value" },
    { file: "features/skills/components/TraceSkillDialog.tsx", text: "JS/TS SDK", kind: "attribute:label", reason: "technical-value" },
    { file: "features/skills/components/TraceSkillDialog.tsx", text: "Python SDK", kind: "attribute:label", reason: "technical-value" },
    { file: "features/skills/components/TraceSkillDialog.tsx", text: "OTEL", kind: "attribute:label", reason: "technical-value" },
  ],
};
