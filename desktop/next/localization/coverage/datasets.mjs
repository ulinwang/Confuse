const serverValue = "server-value";
const technicalValue = "technical-value";
const code = "code";

export const coverage = {
  pending: true,
  status: "pending-quoted-source-keys",
  notes: "All nine dataset routes, legacy runs, experiments, comparison, CSV/schema and version states are adapted. Three quoted UI messages await the shared M24 parser fix; data payloads and exact technical examples are reviewed ignores.",
  reviewedIgnores: [
    {
      file: "features/datasets/components/NewDatasetItemForm.tsx",
      text: '{ "question": "What is the capital of England?" }',
      kind: "attribute:placeholder",
      reason: code,
    },
    {
      file: "features/datasets/components/NewDatasetItemForm.tsx",
      text: '{ "answer": "London" }',
      kind: "attribute:placeholder",
      reason: code,
    },
    {
      file: "features/batch-actions/components/AddObservationsToDatasetDialog/components/CustomMappingEditor.tsx",
      text: "$.path.to.field",
      kind: "attribute:placeholder",
      reason: technicalValue,
    },
    {
      file: "features/batch-actions/components/AddObservationsToDatasetDialog/components/CustomMappingEditor.tsx",
      text: "field_name",
      kind: "attribute:placeholder",
      reason: technicalValue,
    },
    {
      file: "features/batch-actions/components/AddObservationsToDatasetDialog/components/CustomMappingEditor.tsx",
      text: "$.path",
      kind: "attribute:placeholder",
      reason: technicalValue,
    },
    {
      file: "features/datasets/server/dataset-router.ts",
      text: "Either datasetIds, folderPaths, or a batch action query must be provided to delete datasets.",
      reason: serverValue,
    },
    {
      file: "features/datasets/server/dataset-router.ts",
      text: "Dataset not found",
      reason: serverValue,
    },
    {
      file: "features/datasets/server/dataset-router.ts",
      text: "Dataset item not found",
      reason: serverValue,
    },
    {
      file: "features/datasets/server/dataset-router.ts",
      text: "Dataset run not found",
      reason: serverValue,
    },
    {
      file: "features/datasets/server/dataset-router.ts",
      text: '`Invalid remote run URL: ${error instanceof Error ? error.message : "Unknown error"}`',
      reason: serverValue,
    },
    {
      file: "features/datasets/server/dataset-router.ts",
      text: "Secret headers must be re-entered when changing the remote experiment URL",
      reason: serverValue,
    },
    {
      file: "features/datasets/server/dataset-router.ts",
      text: "No remote run URL configured for this dataset",
      reason: serverValue,
    },
    {
      file: "features/datasets/server/dataset-router.ts",
      text: "`Schema validation failed for ${validationResult.errors.length} item(s)`",
      reason: serverValue,
    },
    {
      file: "features/datasets/server/remoteExperimentHelpers.ts",
      text: '`Duplicate header "${rawKey}" (header names are case-insensitive)`',
      reason: serverValue,
    },
    {
      file: "features/datasets/server/remoteExperimentHelpers.ts",
      text: '`Header "${rawKey}" is set by Langfuse and cannot be overridden`',
      reason: serverValue,
    },
    {
      file: "features/datasets/server/remoteExperimentHelpers.ts",
      text: '`Header "${rawKey}" cannot be made secret without providing a value`',
      reason: serverValue,
    },
    {
      file: "features/datasets/server/remoteExperimentHelpers.ts",
      text: '`Header "${rawKey}" secret status can only be changed when providing a value`',
      reason: serverValue,
    },
  ],
};
