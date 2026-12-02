function escapeRegExp(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function replaceGrouped(context, file, matches, replacement) {
  const counts = new Map();
  for (const match of matches) counts.set(match[0], (counts.get(match[0]) ?? 0) + 1);
  if (counts.size === 0) throw new Error(`Missing dataset localization source in ${file}`);
  for (const [before, count] of counts) {
    context.replaceAll(file, before, replacement(before), count);
  }
}

function replaceJsx(context, file, text, expression) {
  const matches = [...context.read(file).matchAll(new RegExp(`>\\s*${escapeRegExp(text)}\\s*<`, "g"))];
  replaceGrouped(context, file, matches, (before) => before.replace(text, `{${expression}}`));
}

function replaceAttribute(context, file, name, text, expression) {
  const doubleQuoted = `${name}="${text}"`;
  const singleQuoted = `${name}='${text}'`;
  const before = context.read(file).includes(doubleQuoted) ? doubleQuoted : singleQuoted;
  context.replaceAll(file, before, `${name}={${expression}}`);
}

function replaceProperty(context, file, name, text, expression) {
  const matches = [...context.read(file).matchAll(new RegExp(`\\b${name}:\\s*${escapeRegExp(JSON.stringify(text))}`, "g"))];
  replaceGrouped(context, file, matches, () => `${name}: ${expression}`);
}

function replaceLiteral(context, file, text, expression, expectedCount) {
  context.replaceAll(file, JSON.stringify(text), expression, expectedCount);
}

export function adapt(context) {
  const { localeHook, replace } = context;
  const jsx = (...args) => replaceJsx(context, ...args);
  const attribute = (...args) => replaceAttribute(context, ...args);
  const property = (...args) => replaceProperty(context, ...args);
  const literal = (...args) => replaceLiteral(context, ...args);
  const hooked = new Set();
  const hook = (file, anchor) => {
    if (!hooked.has(file)) {
      localeHook(file);
      hooked.add(file);
    }
    replace(file, anchor, `${anchor}\n  const { t } = useDesktopLocale("datasets");`);
  };

  const datasetsPage = "features/datasets/DatasetsPage.tsx";
  hook(datasetsPage, "export default function DatasetsPage() {");
  context.replaceAll(datasetsPage, 'title: "Datasets"', 'title: t("Datasets")', 2);
  property(datasetsPage, "description", "Datasets in Langfuse are a collection of inputs (and expected outputs) of an LLM application. They are used to benchmark new releases before deployment to production. See docs to learn more.", 't("Datasets in Langfuse are a collection of inputs (and expected outputs) of an LLM application. They are used to benchmark new releases before deployment to production. See docs to learn more.")');
  attribute(datasetsPage, "text", "New dataset", 't("New dataset")');

  const itemsPage = "features/datasets/DatasetItemsPage.tsx";
  hook(itemsPage, "}) {\n  const { selectedVersion, resetToLatest } = useDatasetVersion();");
  attribute(itemsPage, "aria-label", "Dataset actions", 't("Dataset actions")');
  attribute(itemsPage, "title", "Version History", 't("Version History")');
  attribute(itemsPage, "mobileTitle", "Version History", 't("Version History")');
  replace(itemsPage, "tabs: getDatasetTabs(projectId, datasetId),", 'tabs: getDatasetTabs(projectId, datasetId).map((tab) => ({ ...tab, label: t(tab.value === DATASET_TABS.ITEMS ? "Items" : "Experiments") })),', { allowSourceKeys: ["Items", "Experiments"] });

  const itemPage = "features/datasets/DatasetItemPage.tsx";
  hook(itemPage, "}) {\n  const { selectedVersion, resetToLatest } = useDatasetVersion();");
  attribute(itemPage, "label", "Formatted", 't("Formatted")');
  attribute(itemPage, "label", "Raw", 't("Raw")');
  replace(itemPage, 'isVersionPanelOpen\n                  ? "Hide version history"\n                  : "Show version history"', 'isVersionPanelOpen\n                  ? t("Hide version history")\n                  : t("Show version history")');
  jsx(itemPage, "Hide Version History", 't("Hide Version History")');
  jsx(itemPage, "Show Version History", 't("Show Version History")');
  jsx(itemPage, "Show diff with latest version", 't("Show diff with latest version")');
  jsx(itemPage, "Item unchanged in this version", 't("Item unchanged in this version")');

  const experimentsPage = "features/datasets/DatasetExperimentsPage.tsx";
  hook(experimentsPage, "}) {\n  const capture = usePostHogClientCapture();");
  property(experimentsPage, "title", "Experiment triggered successfully", 't("Experiment triggered successfully")');
  property(experimentsPage, "description", "Waiting for experiment to complete...", 't("Waiting for experiment to complete...")');
  property(experimentsPage, "text", "View experiment", 't("View experiment")');
  jsx(experimentsPage, "Run experiment", 't("Run experiment")');
  attribute(experimentsPage, "aria-label", "Dataset actions", 't("Dataset actions")');
  replace(experimentsPage, '          breadcrumb,\n          tabsProps: {\n            tabs: getDatasetTabs(projectId, datasetId),', '          breadcrumb,\n          tabsProps: {\n            tabs: getDatasetTabs(projectId, datasetId).map((tab) => ({ ...tab, label: t(tab.value === DATASET_TABS.ITEMS ? "Items" : "Experiments") })),', { allowSourceKeys: ["Items", "Experiments"] });
  replace(experimentsPage, '          : undefined,\n        tabsProps: {\n          tabs: getDatasetTabs(projectId, datasetId),', '          : undefined,\n        tabsProps: {\n          tabs: getDatasetTabs(projectId, datasetId).map((tab) => ({ ...tab, label: t(tab.value === DATASET_TABS.ITEMS ? "Items" : "Experiments") })),', { allowSourceKeys: ["Items", "Experiments"] });
  replace(experimentsPage, '{selectedEvaluatorData.evaluator.id ? "Edit" : "Configure"}{" "}\n                Evaluator', '{selectedEvaluatorData.evaluator.id ? t("Edit") : t("Configure")}{" "}\n                {t("Evaluator")}', { allowSourceKeys: ["Evaluator"] });

  const runPage = "features/datasets/DatasetRunPage.tsx";
  hook(runPage, "function DatasetRunLegacy() {");
  property(runPage, "name", "Experiments", 't("Experiments")');
  jsx(runPage, "Compare", 't("Compare")');
  property(runPage, "title", "Delete", 't("Delete")');
  property(runPage, "reason", "Missing permission to delete this run", 't("Missing permission to delete this run")');
  attribute(runPage, "mobileTitle", "Experiment run details", 't("Experiment run details")');
  jsx(runPage, "Experiment run details", 't("Experiment run details")');
  jsx(runPage, "Dataset Version", 't("Dataset Version")');
  attribute(runPage, "title", "Description", 't("Description")');
  attribute(runPage, "title", "Metadata", 't("Metadata")');
  jsx(runPage, "No description or metadata for this run", 't("No description or metadata for this run")');

  const comparePage = "features/datasets/DatasetComparePage.tsx";
  hook(comparePage, "function DatasetCompareLegacy() {");
  replace(comparePage, "title: `Compare runs: ${dataset.data?.name ?? datasetId}`,", 'title: t("Compare runs: {datasetName}", { datasetName: dataset.data?.name ?? datasetId }),', { allowSourceKeys: ["Compare runs: {datasetName}"] });
  property(comparePage, "name", "Datasets", 't("Datasets")');
  property(comparePage, "name", "Experiments", 't("Experiments")');
  property(comparePage, "description", "Compare your dataset runs side by side", 't("Compare your dataset runs side by side")');
  replace(comparePage, "tabs: getDatasetRunCompareTabs(projectId, datasetId),", 'tabs: getDatasetRunCompareTabs(projectId, datasetId).map((tab) => ({ ...tab, label: t(tab.value === DATASET_RUN_COMPARE_TABS.COMPARE ? "Outputs" : "Charts") })),', { allowSourceKeys: ["Outputs", "Charts"] });
  jsx(comparePage, "New experiment", 't("New experiment")');
  attribute(comparePage, "title", "Experiments", 't("Experiments")');
  attribute(comparePage, "placeholder", "Select runs to compare", 't("Select runs to compare")');
  attribute(comparePage, "mobileTitle", "Annotate", 't("Annotate")');
  jsx(comparePage, "Loading annotation data...", 't("Loading annotation data...")');

  const chartsPage = "features/datasets/DatasetCompareChartsPage.tsx";
  hook(chartsPage, "function DatasetCompareChartsLegacy() {");
  replace(chartsPage, "title: `Compare experiments: ${dataset.data?.name ?? datasetId}`,", 'title: t("Compare experiments: {datasetName}", { datasetName: dataset.data?.name ?? datasetId }),', { allowSourceKeys: ["Compare experiments: {datasetName}"] });
  property(chartsPage, "name", "Datasets", 't("Datasets")');
  property(chartsPage, "name", "Experiments", 't("Experiments")');
  property(chartsPage, "description", "Compare your experiments side by side", 't("Compare your experiments side by side")');
  replace(chartsPage, "tabs: getDatasetRunCompareTabs(projectId, datasetId),", 'tabs: getDatasetRunCompareTabs(projectId, datasetId).map((tab) => ({ ...tab, label: t(tab.value === DATASET_RUN_COMPARE_TABS.COMPARE ? "Outputs" : "Charts") })),', { allowSourceKeys: ["Outputs", "Charts"] });
  jsx(chartsPage, "New experiment", 't("New experiment")');
  attribute(chartsPage, "title", "Experiments", 't("Experiments")');
  attribute(chartsPage, "placeholder", "Select runs to compare", 't("Select runs to compare")');
  replace(chartsPage, '? "All charts hidden. Enable them in the Charts dropdown."\n                    : "Select more than one run to generate charts."', '? t("All charts hidden. Enable them in the Charts dropdown.")\n                    : t("Select more than one run to generate charts.")');
  attribute(chartsPage, "title", "Description", 't("Description")');
  literal(chartsPage, "No description", 't("No description")', 1);
  attribute(chartsPage, "title", "Metadata", 't("Metadata")');

  const redirectPage = "features/datasets/DatasetRedirectPage.tsx";
  hook(redirectPage, "export default function DatasetRedirectPage() {");
  jsx(redirectPage, "Redirecting...", 't("Redirecting...")');

  const itemDetail = "features/datasets/components/DatasetItemDetailPage.tsx";
  hook(itemDetail, "}) => {\n  const router = useRouter();");
  replace(itemDetail, "const tabs = getDatasetItemTabs({ projectId, datasetId, itemId }).filter(\n    (tab) => !isExperimentsBetaActive || tab.value !== DATASET_ITEM_TABS.RUNS,\n  );", 'const tabs = getDatasetItemTabs({ projectId, datasetId, itemId }).filter(\n    (tab) => !isExperimentsBetaActive || tab.value !== DATASET_ITEM_TABS.RUNS,\n  ).map((tab) => ({ ...tab, label: t(tab.value === DATASET_ITEM_TABS.ITEM ? "Item" : "Experiments") }));', { allowSourceKeys: ["Item", "Experiments"] });
  property(itemDetail, "name", "Datasets", 't("Datasets")');
  property(itemDetail, "name", "Items", 't("Items")');
  replace(itemDetail, '"Are you sure you want to delete this item? This will also delete all run items that belong to this item."', 't("Are you sure you want to delete this item? This will also delete all run items that belong to this item.")');
  replace(itemDetail, 'return "You do not have permission to modify dataset items.";', 'return t("You do not have permission to modify dataset items.");');
  replace(itemDetail, 'return "Select the latest version to modify this item.";', 'return t("Select the latest version to modify this item.");');
  replace(itemDetail, 'return "Dataset item is not available.";', 'return t("Dataset item is not available.");');
  replace(itemDetail, '? "Archive this item?"\n                          : "Unarchive this item?"', '? t("Archive this item?")\n                          : t("Unarchive this item?")');
  replace(itemDetail, '? "Archiving an item will exclude it from new dataset runs."\n                          : "Unarchiving an item will include it back in new dataset runs."', '? t("Archiving an item will exclude it from new dataset runs.")\n                          : t("Unarchiving an item will include it back in new dataset runs.")');
  replace(itemDetail, '? "Processing..."\n                        : item.data.status === DatasetStatus.ACTIVE\n                          ? "Archive"\n                          : "Unarchive"', '? t("Processing...")\n                        : item.data.status === DatasetStatus.ACTIVE\n                          ? t("Archive")\n                          : t("Unarchive")');
  replace(itemDetail, 'title={`View source ${item.data.sourceObservationId ? "observation" : "trace"}`}', 'title={item.data.sourceObservationId ? t("View source observation") : t("View source trace")}', { allowSourceKeys: ["View source observation", "View source trace"] });
  attribute(itemDetail, "title", "Copy item", 't("Copy item")');
  attribute(itemDetail, "aria-label", "Copy item", 't("Copy item")');
  property(itemDetail, "title", "Edit", 't("Edit")');
  replace(itemDetail, 'title: mutDelete.isPending ? "Deleting..." : "Delete",', 'title: mutDelete.isPending ? t("Deleting...") : t("Delete"),');
  replace(itemDetail, 'actionDisabledReason ?? "Deletion in progress."', 'actionDisabledReason ?? t("Deletion in progress.")');
  attribute(itemDetail, "aria-label", "Item actions", 't("Item actions")');

  const versionedContent = "features/datasets/components/DatasetItemVersionedContent.tsx";
  hook(versionedContent, "}: DatasetItemVersionedContentProps) => {");
  jsx(versionedContent, "Loading...", 't("Loading...")');
  jsx(versionedContent, "Item does not exist at this version", 't("Item does not exist at this version")');
  replace(versionedContent, "This dataset item either had not been created yet or was deleted at\n            the selected version timestamp.", '{t("This dataset item either had not been created yet or was deleted at the selected version timestamp.")}', { allowSourceKeys: ["This dataset item either had not been created yet or was deleted at the selected version timestamp."] });
  jsx(versionedContent, "Cannot show diff", 't("Cannot show diff")');
  jsx(versionedContent, "The latest version of this item does not exist (has been deleted).", 't("The latest version of this item does not exist (has been deleted).")');

  const viewModeContent = "features/datasets/components/DatasetItemViewModeContent.tsx";
  hook(viewModeContent, "}: DatasetItemViewModeContentProps) => {");
  jsx(viewModeContent, "Loading...", 't("Loading...")');
  jsx(viewModeContent, "Dataset item not found", 't("Dataset item not found")');
  jsx(viewModeContent, "This dataset item does not exist or has been deleted.", 't("This dataset item does not exist or has been deleted.")');

  const itemDiff = "features/datasets/components/DatasetItemDiffView.tsx";
  hook(itemDiff, "}: DatasetItemDiffViewProps) => {");
  jsx(itemDiff, "Input", 't("Input")');
  jsx(itemDiff, "Expected Output", 't("Expected Output")');
  jsx(itemDiff, "Metadata", 't("Metadata")');
  attribute(itemDiff, "oldLabel", "Selected Version", 't("Selected Version")');
  attribute(itemDiff, "newLabel", "Latest Version", 't("Latest Version")');

  const itemFields = "features/datasets/components/DatasetItemFields.tsx";
  hook(itemFields, "}: DatasetItemFieldsProps) => {");
  attribute(itemFields, "label", "Input", 't("Input")');
  attribute(itemFields, "label", "Expected output", 't("Expected output")');
  attribute(itemFields, "label", "Metadata", 't("Metadata")');

  const itemPreview = "features/datasets/components/DatasetItemPreviewField.tsx";
  hook(itemPreview, "  feedback: ReactNode;\n}) {");
  jsx(itemPreview, "No value", 't("No value")');

  const itemField = "features/datasets/components/DatasetItemField.tsx";
  hook(itemField, "}: DatasetItemFieldProps) => {");
  jsx(itemField, "empty", 't("empty")');

  const editorLayout = "features/datasets/components/DatasetItemEditorLayout.tsx";
  hook(editorLayout, "  previewDescription: string;\n}) {");
  jsx(editorLayout, "Dataset item preview", 't("Dataset item preview")');

  const fieldSchemaErrors = "features/datasets/components/DatasetItemFieldSchemaErrors.tsx";
  hook(fieldSchemaErrors, "> = ({ errors, showDatasetName = false }) => {");
  attribute(fieldSchemaErrors, "title", "Schema validation failed", 't("Schema validation failed")');

  const mediaAttachments = "features/datasets/components/DatasetItemMediaAttachments.tsx";
  hook(mediaAttachments, "  const inputRef = useRef<HTMLInputElement>(null);");
  hook(mediaAttachments, "function CopyFieldValueButton({ value }: { value: string }) {");
  hook(mediaAttachments, "  media: Omit<MediaReturnType, \"field\">[];\n  referenceStrings?: string[];\n  pendingUploads?: PendingMediaUpload[];\n}) {");
  attribute(mediaAttachments, "title", "Attach media", 't("Attach media")');
  attribute(mediaAttachments, "title", "Copy to clipboard", 't("Copy to clipboard")');
  jsx(mediaAttachments, "Attachments", 't("Attachments")');

  const editItem = "features/datasets/components/EditDatasetItemDialog.tsx";
  replace(editItem, "const formSchema = z.object({", 'const createFormSchema = (t: ReturnType<typeof useDesktopLocale>["t"]) => z.object({');
  replace(editItem, "type EditDatasetItemDialogProps = {", "type EditDatasetItemDialogProps = {");
  hook(editItem, "}: EditDatasetItemDialogProps) => {");
  property(editItem, "message", "Invalid input. Please provide a JSON object or double-quoted string.", 't("Invalid input. Please provide a JSON object or double-quoted string.")');
  replace(editItem, "resolver: zodResolver(formSchema),", "resolver: zodResolver(createFormSchema(t)),");
  replace(editItem, "function onSubmit(values: z.infer<typeof formSchema>) {", "function onSubmit(values: z.infer<ReturnType<typeof createFormSchema>>) {");
  jsx(editItem, "Edit Dataset Item", 't("Edit Dataset Item")');
  jsx(editItem, "Error:", 't("Error:")');
  jsx(editItem, "Cancel", 't("Cancel")');
  hook(editItem, "  pendingUploads: PendingMediaUpload[];\n}) => {");
  jsx(editItem, "Save changes", 't("Save changes")');

  const newItem = "features/datasets/components/NewDatasetItemForm.tsx";
  replace(newItem, "const formSchema = z.object({", 'const createFormSchema = (t: ReturnType<typeof useDesktopLocale>["t"]) => z.object({');
  replace(newItem, "type NewDatasetItemFormValues = z.infer<typeof formSchema>;", "type NewDatasetItemFormValues = z.infer<ReturnType<typeof createFormSchema>>;");
  hook(newItem, "export function NewDatasetItemForm(props: NewDatasetItemFormProps) {");
  jsx(newItem, "Datasets could not be loaded.", 't("Datasets could not be loaded.")');
  jsx(newItem, "Try again", 't("Try again")');
  hook(newItem, "}: NewDatasetItemFormProps & {\n  initialValues: NewDatasetItemFormValues;\n  datasets: DatasetWithSchema[];\n}) {");
  property(newItem, "message", "Invalid input. Please provide a JSON object or double-quoted string.", 't("Invalid input. Please provide a JSON object or double-quoted string.")');
  literal(newItem, "Select at least one dataset", 't("Select at least one dataset")', 1);
  replace(newItem, "resolver: zodResolver(formSchema),", "resolver: zodResolver(createFormSchema(t)),");
  literal(newItem, "Select a dataset first", 't("Select a dataset first")', 1);
  literal(newItem, "Choose a dataset before attaching media.", 't("Choose a dataset before attaching media.")', 1);
  jsx(newItem, "Target datasets", 't("Target datasets")');
  attribute(newItem, "aria-label", "Target datasets", 't("Target datasets")');
  literal(newItem, "(current)", 't("(current)")', 1);
  attribute(newItem, "placeholder", "Select datasets", 't("Select datasets")');
  attribute(newItem, "searchPlaceholder", "Search datasets...", 't("Search datasets...")');
  attribute(newItem, "emptyMessage", "No datasets found.", 't("No datasets found.")');
  attribute(newItem, "text", "Create dataset", 't("Create dataset")');
  jsx(newItem, "Input", 't("Input")');
  jsx(newItem, "Expected output", 't("Expected output")');
  jsx(newItem, "Metadata", 't("Metadata")');
  jsx(newItem, "Error:", 't("Error:")');
  hook(newItem, "  pendingUploads: PendingMediaUpload[];\n}) => {");
  replace(newItem, "      Add\n      {selectedDatasetCount > 1\n        ? ` to ${selectedDatasetCount} datasets`\n        : \" to dataset\"}", '      {selectedDatasetCount === 1 ? t("Add to dataset") : t("Add to {count} datasets", { count: selectedDatasetCount })}', { allowSourceKeys: ["Add to dataset", "Add to {count} datasets"] });

  const newItemButton = "features/datasets/components/NewDatasetItemButton.tsx";
  hook(newItemButton, "  const [open, setOpen] = useState(false);");
  jsx(newItemButton, "New item", 't("New item")');
  jsx(newItemButton, "Create new dataset item", 't("Create new dataset item")');

  const existingObject = "features/datasets/components/NewDatasetItemFromExistingObjectDialogController.tsx";
  hook(existingObject, "  const submissionPending = useRef(false);");
  jsx(existingObject, "Add item to datasets", 't("Add item to datasets")');

  const versionHistory = "features/datasets/components/DatasetVersionHistoryPanel.tsx";
  hook(versionHistory, "}: DatasetVersionHistoryPanelProps) {");
  replace(versionHistory, '  const { t } = useDesktopLocale("datasets");', '  const { t, formatDate, formatRelativeTime } = useDesktopLocale("datasets");');
  replace(versionHistory, 'const dateLabel = format(version, "MMM d, yyyy \'at\' h:mm a");', 'const dateLabel = formatDate(version, { year: "numeric", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });');
  replace(versionHistory, "{formatDistanceToNow(version, { addSuffix: true })}", "{formatRelativeTime(version)}");
  property(versionHistory, "title", "Copied!", 't("Copied!")');
  replace(versionHistory, "description: `Version timestamp: ${isoTimestamp}`,", 'description: t("Version timestamp: {timestamp}", { timestamp: isoTimestamp }),', { allowSourceKeys: ["Version timestamp: {timestamp}"] });
  jsx(versionHistory, "No versions found", 't("No versions found")');
  attribute(versionHistory, "title", "Item modified in this version", 't("Item modified in this version")');
  jsx(versionHistory, "Latest", 't("Latest")');
  property(versionHistory, "title", "Copy version timestamp (UTC)", 't("Copy version timestamp (UTC)")');
  property(versionHistory, "title", "How to use in experiments", 't("How to use in experiments")');
  jsx(versionHistory, "Version actions", 't("Version actions")');
  jsx(versionHistory, "Version History", 't("Version History")');
  replace(versionHistory, '{versions.length} version{versions.length !== 1 ? "s" : ""}', '{t(versions.length === 1 ? "{count} version" : "{count} versions", { count: versions.length })}', { allowSourceKeys: ["{count} version", "{count} versions"] });
  replace(versionHistory, "Today ({groupedVersions.today.length})", '{t("Today ({count})", { count: groupedVersions.today.length })}', { allowSourceKeys: ["Today ({count})"] });
  replace(versionHistory, "Yesterday ({groupedVersions.yesterday.length})", '{t("Yesterday ({count})", { count: groupedVersions.yesterday.length })}', { allowSourceKeys: ["Yesterday ({count})"] });
  replace(versionHistory, "Last 7 Days ({groupedVersions.last7Days.length})", '{t("Last 7 Days ({count})", { count: groupedVersions.last7Days.length })}', { allowSourceKeys: ["Last 7 Days ({count})"] });
  replace(versionHistory, "Last 30 Days ({groupedVersions.last30Days.length})", '{t("Last 30 Days ({count})", { count: groupedVersions.last30Days.length })}', { allowSourceKeys: ["Last 30 Days ({count})"] });
  replace(versionHistory, "Older ({groupedVersions.older.length})", '{t("Older ({count})", { count: groupedVersions.older.length })}', { allowSourceKeys: ["Older ({count})"] });

  const datasetsTable = "features/datasets/components/DatasetsTable.tsx";
  hook(datasetsTable, "  store: DatasetsTableStore;\n}) {");
  property(datasetsTable, "title", "Datasets deleted", 't("Datasets deleted")');
  property(datasetsTable, "description", "Selected datasets will be deleted. Associated run items and media links are cleaned up asynchronously.", 't("Selected datasets will be deleted. Associated run items and media links are cleaned up asynchronously.")');
  property(datasetsTable, "label", "Delete", 't("Delete")');
  property(datasetsTable, "description", "This action cannot be undone. Selected folders delete all datasets contained in them.", 't("This action cannot be undone. Selected folders delete all datasets contained in them.")');
  hook(datasetsTable, "export function DatasetsTable(props: { projectId: string }) {");
  property(datasetsTable, "header", "Name", 't("Name")');
  property(datasetsTable, "header", "Description", 't("Description")');
  property(datasetsTable, "header", "Items", 't("Items")');
  property(datasetsTable, "header", "Experiments", 't("Experiments")');
  property(datasetsTable, "header", "Created", 't("Created")');
  property(datasetsTable, "header", "Last Run", 't("Last Run")');
  property(datasetsTable, "header", "Input Schema", 't("Input Schema")');
  property(datasetsTable, "header", "Expected Output Schema", 't("Expected Output Schema")');
  property(datasetsTable, "header", "Metadata", 't("Metadata")');
  property(datasetsTable, "header", "Actions", 't("Actions")');
  attribute(datasetsTable, "label", "Edit", 't("Edit")');
  attribute(datasetsTable, "aria-label", "edit", 't("edit")');
  attribute(datasetsTable, "label", "Delete", 't("Delete")');
  attribute(datasetsTable, "aria-label", "delete", 't("delete")');

  const itemsTable = "features/datasets/components/DatasetItemsTable.tsx";
  hook(itemsTable, "  const { setDetailPageList } = useDetailPageLists();");
  property(itemsTable, "header", "Item id", 't("Item id")');
  property(itemsTable, "header", "Source", 't("Source")');
  property(itemsTable, "header", "Status", 't("Status")');
  property(itemsTable, "header", "Created At", 't("Created At")');
  property(itemsTable, "header", "Input", 't("Input")');
  property(itemsTable, "header", "Expected Output", 't("Expected Output")');
  property(itemsTable, "header", "Metadata", 't("Metadata")');
  property(itemsTable, "header", "Actions", 't("Actions")');
  property(itemsTable, "description", "Link to the source trace based on which this item was added", 't("Link to the source trace based on which this item was added")');
  jsx(itemsTable, "Actions", 't("Actions")');
  jsx(itemsTable, "Edit", 't("Edit")');
  replace(itemsTable, '{status === DatasetStatus.ARCHIVED ? "Unarchive" : "Archive"}', '{status === DatasetStatus.ARCHIVED ? t("Unarchive") : t("Archive")}');
  replace(itemsTable, '"Are you sure you want to delete this item? This will also delete all run items that belong to this item."', 't("Are you sure you want to delete this item? This will also delete all run items that belong to this item.")');
  jsx(itemsTable, "Delete", 't("Delete")');

  const datasetRuns = "features/datasets/components/DatasetRunsTable.tsx";
  hook(datasetRuns, "}) => {\n  const capture = usePostHogClientCapture();");
  attribute(datasetRuns, "title", "Please confirm", 't("Please confirm")');
  replace(datasetRuns, "text={`This action cannot be undone and removes all the data associated with ${selectedRunIds.length} dataset run${selectedRunIds.length > 1 ? \"s\" : \"\"}.`}", 'text={t(selectedRunIds.length === 1 ? "This action cannot be undone and removes all the data associated with {count} dataset run." : "This action cannot be undone and removes all the data associated with {count} dataset runs.", { count: selectedRunIds.length })}', { allowSourceKeys: ["This action cannot be undone and removes all the data associated with {count} dataset run.", "This action cannot be undone and removes all the data associated with {count} dataset runs."] });
  attribute(datasetRuns, "confirmLabel", "Delete Experiments", 't("Delete Experiments")');
  property(datasetRuns, "title", "Compare", 't("Compare")');
  property(datasetRuns, "title", "Delete", 't("Delete")');
  replace(datasetRuns, "Actions ({selectedRunIds.length} selected)", '{t("Actions ({count} selected)", { count: selectedRunIds.length })}', { allowSourceKeys: ["Actions ({count} selected)"] });
  hook(datasetRuns, "  },\n) {");
  attribute(datasetRuns, "aria-label", "Select all", 't("Select all")');
  attribute(datasetRuns, "aria-label", "Select row", 't("Select row")');
  property(datasetRuns, "header", "Name", 't("Name")');
  property(datasetRuns, "header", "Id", 't("Id")');
  property(datasetRuns, "header", "Description", 't("Description")');
  property(datasetRuns, "header", "Run Items", 't("Run Items")');
  property(datasetRuns, "header", "Latency (avg)", 't("Latency (avg)")');
  property(datasetRuns, "header", "Trace Cost (avg)", 't("Trace Cost (avg)")');
  property(datasetRuns, "header", "Trace Cost (sum)", 't("Trace Cost (sum)")');
  property(datasetRuns, "header", "Run-Level Scores", 't("Run-Level Scores")');
  property(datasetRuns, "header", "Run Item Scores", 't("Run Item Scores")');
  property(datasetRuns, "header", "Created", 't("Created")');
  property(datasetRuns, "header", "Metadata", 't("Metadata")');
  property(datasetRuns, "header", "Actions", 't("Actions")');
  jsx(datasetRuns, "Actions", 't("Actions")');
  jsx(datasetRuns, "Delete", 't("Delete")');
  property(datasetRuns, "description", "No chart data available for the selected runs.", 't("No chart data available for the selected runs.")');
  hook(datasetRuns, "export function DatasetRunsTable(props: DatasetRunsTableProps) {");
  attribute(datasetRuns, "text", "This action cannot be undone. Traces linked to this run must be deleted manually.", 't("This action cannot be undone. Traces linked to this run must be deleted manually.")');
  attribute(datasetRuns, "confirmLabel", "Delete Dataset Run", 't("Delete Dataset Run")');

  const datasetForm = "features/datasets/components/DatasetForm.tsx";
  hook(datasetForm, "export const DatasetForm = (props: DatasetFormProps) => {");
  replace(datasetForm, '  const { t } = useDesktopLocale("datasets");', '  const { t, rich } = useDesktopLocale("datasets");');
  replace(datasetForm, "const jsonSchemaStringValidator = z.string().refine(", 'const createJsonSchemaStringValidator = (t: ReturnType<typeof useDesktopLocale>["t"]) => z.string().refine(');
  property(datasetForm, "message", "Must be a valid JSON Schema", 't("Must be a valid JSON Schema")');
  replace(datasetForm, "const formSchema = z.object({", 'const createFormSchema = (t: ReturnType<typeof useDesktopLocale>["t"]) => z.object({');
  property(datasetForm, "message", "Invalid input. Please provide a JSON object or double-quoted string.", 't("Invalid input. Please provide a JSON object or double-quoted string.")');
  context.replaceAll(datasetForm, "inputSchema: jsonSchemaStringValidator,\n  expectedOutputSchema: jsonSchemaStringValidator,", "inputSchema: createJsonSchemaStringValidator(t),\n  expectedOutputSchema: createJsonSchemaStringValidator(t),", 1);
  replace(datasetForm, "resolver: zodResolver(formSchema),", "resolver: zodResolver(createFormSchema(t)),");
  replace(datasetForm, "errorMessage: \"Dataset name already exists.\",", 'errorMessage: t("Dataset name already exists."),');
  replace(datasetForm, "async function onSubmit(values: z.infer<typeof formSchema>) {", "async function onSubmit(values: z.infer<ReturnType<typeof createFormSchema>>) {");
  literal(datasetForm, "Could not save the dataset. Please try again.", 't("Could not save the dataset. Please try again.")', 1);
  jsx(datasetForm, "Name", 't("Name")');
  replace(datasetForm, "                    Use slashes &apos;/&apos; in dataset names to organize them\n                    into <em>folders</em>.", `                    {rich("Use slashes '/' in dataset names to organize them into {folders}.", { folders: <em>{t("folders")}</em> })}`, { allowSourceKeys: ["Use slashes '/' in dataset names to organize them into {folders}.", "folders"] });
  jsx(datasetForm, "Description (optional)", 't("Description (optional)")');
  jsx(datasetForm, "Metadata (optional)", 't("Metadata (optional)")');
  attribute(datasetForm, "label", "Input schema", 't("Input schema")');
  attribute(datasetForm, "description", "Validate dataset item inputs against a JSON Schema. All new and existing items must conform to this schema.", 't("Validate dataset item inputs against a JSON Schema. All new and existing items must conform to this schema.")');
  attribute(datasetForm, "label", "Expected output schema", 't("Expected output schema")');
  attribute(datasetForm, "description", "Validate dataset item expected outputs against a JSON Schema. All new and existing items must conform to this schema.", 't("Validate dataset item expected outputs against a JSON Schema. All new and existing items must conform to this schema.")');
  jsx(datasetForm, "Back", 't("Back")');
  replace(datasetForm, '{props.mode === "create" ? "Create dataset" : "Update dataset"}', '{props.mode === "create" ? t("Create dataset") : t("Update dataset")}');

  const createDataset = "features/datasets/components/CreateDatasetDialogContent.tsx";
  hook(createDataset, "}: CreateDatasetDialogContentProps) {");
  jsx(createDataset, "Create new dataset", 't("Create new dataset")');

  const updateDataset = "features/datasets/components/UpdateDatasetDialogContent.tsx";
  hook(updateDataset, "}: UpdateDatasetDialogContentProps) {");
  jsx(updateDataset, "Update dataset", 't("Update dataset")');

  const actionMenu = "features/datasets/components/DatasetActionMenu.tsx";
  hook(actionMenu, "  updateControl: ActionControl;\n}) {");
  property(actionMenu, "title", "Edit", 't("Edit")');
  property(actionMenu, "title", "Duplicate", 't("Duplicate")');
  property(actionMenu, "title", "Delete", 't("Delete")');
  property(actionMenu, "title", "Manage Evaluators", 't("Manage Evaluators")');
  replace(actionMenu, "[deleteControl, duplicateControl, manageEvaluatorsHref, updateControl],", "[deleteControl, duplicateControl, manageEvaluatorsHref, updateControl, t],");

  const deleteDataset = "features/datasets/components/DeleteDatasetDialog.tsx";
  hook(deleteDataset, "}) {\n  const router = useRouter();");
  attribute(deleteDataset, "title", "Please confirm", 't("Please confirm")');
  attribute(deleteDataset, "text", "This action cannot be undone and removes all the data associated with this dataset.", 't("This action cannot be undone and removes all the data associated with this dataset.")');
  attribute(deleteDataset, "confirmLabel", "Delete dataset", 't("Delete dataset")');

  const duplicateDataset = "features/datasets/components/DuplicateDatasetDialogController.tsx";
  hook(duplicateDataset, "}) {\n  const router = useRouter();");
  property(duplicateDataset, "reason", "You don't have permission to duplicate this dataset.", `t("You don't have permission to duplicate this dataset.")`);
  attribute(duplicateDataset, "title", "Duplicate dataset?", 't("Duplicate dataset?")');
  attribute(duplicateDataset, "text", "This creates a copy of the dataset and all of its items.", 't("This creates a copy of the dataset and all of its items.")');
  attribute(duplicateDataset, "confirmLabel", "Duplicate dataset", 't("Duplicate dataset")');

  const deleteDatasetRun = "features/datasets/components/DeleteDatasetRunDialogController.tsx";
  hook(deleteDatasetRun, "}) => {\n  const capture = usePostHogClientCapture();");
  attribute(deleteDatasetRun, "title", "Please confirm", 't("Please confirm")');
  attribute(deleteDatasetRun, "text", "This action cannot be undone. Traces linked to this run must be deleted manually.", 't("This action cannot be undone. Traces linked to this run must be deleted manually.")');
  attribute(deleteDatasetRun, "confirmLabel", "Delete Dataset Run", 't("Delete Dataset Run")');

  const annotationPanel = "features/datasets/components/AnnotationPanel.tsx";
  hook(annotationPanel, "}) {\n  const { traceId, observationId } = activeCell;");
  attribute(annotationPanel, "aria-label", "Close annotation panel", 't("Close annotation panel")');
  replace(annotationPanel, "API and eval scores visible on left. Add manual annotations\n                above.", '{t("API and eval scores visible on left. Add manual annotations above.")}', { allowSourceKeys: ["API and eval scores visible on left. Add manual annotations above."] });

  const notFound = "features/datasets/components/NotFoundCard.tsx";
  hook(notFound, "  singleLine?: boolean;\n}) => {");
  replace(notFound, "title={`The ${itemType} is either still being processed or has been deleted.`}", 'title={t("The {itemType} is either still being processed or has been deleted.", { itemType: t(itemType === "trace" ? "trace" : "observation") })}', { allowSourceKeys: ["The {itemType} is either still being processed or has been deleted."] });
  replace(notFound, ">\n          The {itemType} is either still being processed or has been deleted.", '>{t("The {itemType} is either still being processed or has been deleted.", { itemType: t(itemType === "trace" ? "trace" : "observation") })}', { allowSourceKeys: ["The {itemType} is either still being processed or has been deleted."] });
  replace(notFound, ">\n        The {itemType} is either still being processed or has been deleted.", '>{t("The {itemType} is either still being processed or has been deleted.", { itemType: t(itemType === "trace" ? "trace" : "observation") })}', { allowSourceKeys: ["The {itemType} is either still being processed or has been deleted."] });
  jsx(notFound, "Not found", 't("Not found")');

  const runItemsByItem = "features/datasets/components/DatasetRunItemsByItemTable.tsx";
  hook(runItemsByItem, "}) {\n  const { setDetailPageList } = useDetailPageLists();");
  property(runItemsByItem, "header", "Run Name", 't("Run Name")');
  property(runItemsByItem, "header", "Run At", 't("Run At")');
  property(runItemsByItem, "header", "Trace Input", 't("Trace Input")');
  property(runItemsByItem, "header", "Trace Output", 't("Trace Output")');
  property(runItemsByItem, "header", "Expected Output", 't("Expected Output")');
  property(runItemsByItem, "header", "Trace", 't("Trace")');
  property(runItemsByItem, "header", "Latency", 't("Latency")');
  property(runItemsByItem, "header", "Cost", 't("Cost")');
  property(runItemsByItem, "header", "Scores", 't("Scores")');
  replace(runItemsByItem, "value: `Trace: ${trace.traceId}, Observation: ${trace.observationId}`,", 'value: t("Trace: {traceId}, Observation: {observationId}", { traceId: trace.traceId, observationId: trace.observationId }),', { allowSourceKeys: ["Trace: {traceId}, Observation: {observationId}"] });
  replace(runItemsByItem, "value: `Trace: ${trace.traceId}`,", 'value: t("Trace: {traceId}", { traceId: trace.traceId }),', { allowSourceKeys: ["Trace: {traceId}"] });

  const runItemsByRun = "features/datasets/components/DatasetRunItemsByRunTable.tsx";
  hook(runItemsByRun, "}) {\n  const { projectId, datasetId, datasetRunId, datasetVersion } = props;");
  property(runItemsByRun, "header", "Dataset Item", 't("Dataset Item")');
  property(runItemsByRun, "header", "Run At", 't("Run At")');
  property(runItemsByRun, "header", "Trace", 't("Trace")');
  property(runItemsByRun, "header", "Latency", 't("Latency")');
  property(runItemsByRun, "header", "Cost", 't("Cost")');
  property(runItemsByRun, "header", "Scores", 't("Scores")');
  property(runItemsByRun, "header", "Trace Input", 't("Trace Input")');
  property(runItemsByRun, "header", "Output", 't("Output")');
  property(runItemsByRun, "header", "Expected Output", 't("Expected Output")');
  replace(runItemsByRun, "value: `Trace: ${trace.traceId}, Observation: ${trace.observationId}`,", 'value: t("Trace: {traceId}, Observation: {observationId}", { traceId: trace.traceId, observationId: trace.observationId }),', { allowSourceKeys: ["Trace: {traceId}, Observation: {observationId}"] });
  replace(runItemsByRun, "value: `Trace: ${trace.traceId}`,", 'value: t("Trace: {traceId}", { traceId: trace.traceId }),', { allowSourceKeys: ["Trace: {traceId}"] });

  const compareRuns = "features/datasets/components/DatasetCompareRunsTable.tsx";
  hook(compareRuns, "    useDatasetCompareFields();");
  property(compareRuns, "header", "Item id", 't("Item id")');
  property(compareRuns, "header", "Input", 't("Input")');
  property(compareRuns, "header", "Expected Output", 't("Expected Output")');
  property(compareRuns, "header", "Metadata", 't("Metadata")');
  replace(compareRuns, "getDatasetRunAggregateColumnProps(cellsLoading)", "getDatasetRunAggregateColumnProps(cellsLoading, t)");
  jsx(compareRuns, "Within each experiment", 't("Within each experiment")');
  replace(compareRuns, '["output", "Output"],', '["output", t("Output")],');
  replace(compareRuns, '["scores", "Scores"],', '["scores", t("Scores")],');
  replace(compareRuns, '["resourceMetrics", "Latency and cost"],', '["resourceMetrics", t("Latency and cost")],');
  jsx(compareRuns, "No dataset run items match the current filters.", 't("No dataset run items match the current filters.")');
  jsx(compareRuns, "Adjust or clear filters to compare items again.", 't("Adjust or clear filters to compare items again.")');

  const aggregateCell = "features/datasets/components/DatasetAggregateTableCell.tsx";
  hook(aggregateCell, "}) => {\n  const router = useRouter();");
  jsx(aggregateCell, "No scores", 't("No scores")');
  jsx(aggregateCell, "Annotate", 't("Annotate")');
  attribute(aggregateCell, "title", "View trace/observation", 't("View trace/observation")');

  const aggregateColumns = "features/datasets/components/DatasetRunAggregateColumnHelpers.tsx";
  hook(aggregateColumns, "function BaselineToggle({ runId }: { runId: string }) {");
  replace(aggregateColumns, 'isHovered && !justSetBaselineRef.current ? "Clear baseline" : "Baseline";', 'isHovered && !justSetBaselineRef.current ? t("Clear baseline") : t("Baseline");');
  replace(aggregateColumns, 'const comparisonText = isHovered ? "Set as baseline" : "Comparison";', 'const comparisonText = isHovered ? t("Set as baseline") : t("Comparison");');
  replace(aggregateColumns, 'const text = hasBaseline ? selectedText : "Set as baseline";', 'const text = hasBaseline ? selectedText : t("Set as baseline");');
  replace(aggregateColumns, "export const getDatasetRunAggregateColumnProps = (isLoading: boolean) => ({", 'export const getDatasetRunAggregateColumnProps = (isLoading: boolean, t: ReturnType<typeof useDesktopLocale>["t"]) => ({');
  property(aggregateColumns, "header", "Experiments", 't("Experiments")');

  const analytics = "features/datasets/components/DatasetAnalytics.tsx";
  hook(analytics, "}) {\n  const capture = usePostHogClientCapture();");
  attribute(analytics, "placeholder", "Search...", 't("Search...")');
  attribute(analytics, "title", "Charts", 't("Charts")');
  replace(analytics, 'groupedOptions={[{ label: "Scores", options: props.scoreOptions }]}', 'groupedOptions={[{ label: t("Scores"), options: props.scoreOptions }]}');
  jsx(analytics, "Hide all charts", 't("Hide all charts")');

  const schemaHover = "features/datasets/components/DatasetSchemaHoverCard.tsx";
  hook(schemaHover, "}) => {");
  replace(schemaHover, 'schemaType === "input" ? "Input Schema" : "Expected Output Schema";', 'schemaType === "input" ? t("Input Schema") : t("Expected Output Schema");');
  replace(schemaHover, "Learn more about{\" \"}", '{t("Learn more about")}{" "}');
  jsx(schemaHover, "JSON Schema", 't("JSON Schema")');
  jsx(schemaHover, "Example Object", 't("Example Object")');
  replace(schemaHover, "aria-label={`View ${title}`}", 'aria-label={t("View {title}", { title })}', { allowSourceKeys: ["View {title}"] });
  jsx(schemaHover, "Schema enforced", 't("Schema enforced")');

  const csvColumns = "features/datasets/components/CsvColumnsCard.tsx";
  hook(csvColumns, "  columnCount: number;\n}) {");
  jsx(csvColumns, "CSV Columns", 't("CSV Columns")');
  replace(csvColumns, '{columnCount} {columnCount === 1 ? "column" : "columns"}', '{t(columnCount === 1 ? "{count} column" : "{count} columns", { count: columnCount })}', { allowSourceKeys: ["{count} column", "{count} columns"] });
  jsx(csvColumns, "Tip:", 't("Tip:")');
  replace(csvColumns, "Drag columns from this\n            list to the mapping fields on the right.", '{t("Drag columns from this list to the mapping fields on the right.")}', { allowSourceKeys: ["Drag columns from this list to the mapping fields on the right."] });

  const mappingCard = "features/datasets/components/MappingCard.tsx";
  hook(mappingCard, "}: MappingCardProps) {");
  jsx(mappingCard, "Map to Dataset Items", 't("Map to Dataset Items")');
  jsx(mappingCard, "Input", 't("Input")');
  jsx(mappingCard, "Direct Mapping", 't("Direct Mapping")');
  replace(mappingCard, '? "Map entire CSV columns directly to the input field."\n                      : "Map CSV columns to individual schema fields."', '? t("Map entire CSV columns directly to the input field.")\n                      : t("Map CSV columns to individual schema fields.")');
  jsx(mappingCard, "Expected Output", 't("Expected Output")');
  jsx(mappingCard, "Direct mapping", 't("Direct mapping")');
  replace(mappingCard, '? "Map entire CSV columns directly to the expected output field."\n                        : "Map CSV columns to individual schema fields."', '? t("Map entire CSV columns directly to the expected output field.")\n                        : t("Map CSV columns to individual schema fields.")');
  jsx(mappingCard, "Metadata", 't("Metadata")');

  const csvValidation = "features/datasets/components/CsvImportValidationError.tsx";
  hook(csvValidation, "> = ({ errors }) => {");
  attribute(csvValidation, "title", "Schema validation failed", 't("Schema validation failed")');
  replace(csvValidation, '? `${errorCount}+ items failed validation. Showing first ${errorCount} errors.`\n              : `${errorCount} item${errorCount === 1 ? "" : "s"} failed validation.`}', '? t("{count}+ items failed validation. Showing first {count} errors.", { count: errorCount })\n              : t(errorCount === 1 ? "{count} item failed validation." : "{count} items failed validation.", { count: errorCount })}', { allowSourceKeys: ["{count}+ items failed validation. Showing first {count} errors.", "{count} item failed validation.", "{count} items failed validation."] });
  replace(csvValidation, "The CSV data does not match the required schema for this dataset.\n            Fix the errors in your CSV file and try importing again.", '{t("The CSV data does not match the required schema for this dataset. Fix the errors in your CSV file and try importing again.")}', { allowSourceKeys: ["The CSV data does not match the required schema for this dataset. Fix the errors in your CSV file and try importing again."] });
  attribute(csvValidation, "label", "Show error details", 't("Show error details")');
  attribute(csvValidation, "expandedLabel", "Hide error details", 't("Hide error details")');
  replace(csvValidation, "CSV Row {error.itemIndex + 2}:", '{t("CSV Row {row}", { row: error.itemIndex + 2 })}:', { allowSourceKeys: ["CSV Row {row}"] });
  replace(csvValidation, '? "Input"\n                        : error.field === "metadata"\n                          ? "Metadata"\n                          : "Expected Output"}', '? t("Input")\n                        : error.field === "metadata"\n                          ? t("Metadata")\n                          : t("Expected Output")}');
  replace(csvValidation, "Fix these errors to see if there are additional validation\n                  issues.", '{t("Fix these errors to see if there are additional validation issues.")}', { allowSourceKeys: ["Fix these errors to see if there are additional validation issues."] });

  const schemaValidation = "features/datasets/components/DatasetSchemaValidationError.tsx";
  hook(schemaValidation, "> = ({ projectId, datasetId, errors }) => {");
  attribute(schemaValidation, "title", "Schema validation failed", 't("Schema validation failed")');
  replace(schemaValidation, '? `More than 10 items failed validation. Showing first 10 errors.`\n              : `${errorCount} item${errorCount === 1 ? "" : "s"} failed validation.`}', '? t("More than 10 items failed validation. Showing first 10 errors.")\n              : t(errorCount === 1 ? "{count} item failed validation." : "{count} items failed validation.", { count: errorCount })}', { allowSourceKeys: ["More than 10 items failed validation. Showing first 10 errors.", "{count} item failed validation.", "{count} items failed validation."] });
  attribute(schemaValidation, "label", "Show error details", 't("Show error details")');
  attribute(schemaValidation, "expandedLabel", "Hide error details", 't("Hide error details")');
  replace(schemaValidation, "Item: {error.datasetItemId}", '{t("Item:")} {error.datasetItemId}');
  replace(schemaValidation, '{error.field === "input" ? "Input" : "Expected Output"}', '{error.field === "input" ? t("Input") : t("Expected Output")}');
  replace(schemaValidation, "Path {err.path}", '{t("Path")} {err.path}');
  replace(schemaValidation, "Fix these errors to see if there are additional validation\n                  issues.", '{t("Fix these errors to see if there are additional validation issues.")}', { allowSourceKeys: ["Fix these errors to see if there are additional validation issues."] });

  const csvDialog = "features/datasets/components/CsvUploadDialog.tsx";
  hook(csvDialog, "  const [preview, setPreview] = useState<CsvPreviewResult | null>(null);");
  replace(csvDialog, ">\n            Upload CSV\n            {csvFile", '>{t("Upload CSV")}\n            {csvFile');

  const previewCsv = "features/datasets/components/PreviewCsvImport.tsx";
  hook(previewCsv, "  const capture = usePostHogClientCapture();");
  jsx(previewCsv, "Force Objects", 't("Force Objects")');
  attribute(previewCsv, "label", 'When a single csv column is mapped to a dataset item field, wrap its value in an object instead of using the raw value. Example: {"columnName": "value"} instead of "value"', `t('When a single csv column is mapped to a dataset item field, wrap its value in an object instead of using the raw value. Example: {"columnName": "value"} instead of "value"')`);
  jsx(previewCsv, "Cancel", 't("Cancel")');
  replace(previewCsv, '? "Importing..."\n            : "Import"}', '? t("Importing...")\n            : t("Import")}');

  const uploadCsv = "features/datasets/components/UploadDatasetCsv.tsx";
  hook(uploadCsv, "  setCsvFile: (file: File | null) => void;\n}) => {");
  literal(uploadCsv, "Invalid file type", 't("Invalid file type")', 1);
  literal(uploadCsv, "Please select a valid CSV file", 't("Please select a valid CSV file")', 1);
  literal(uploadCsv, "File too large", 't("File too large")', 1);
  literal(uploadCsv, "Maximum file size is 10MB", 't("Maximum file size is 10MB")', 1);
  literal(uploadCsv, "Invalid CSV", 't("Invalid CSV")', 1);
  literal(uploadCsv, "CSV must have at least 1 column", 't("CSV must have at least 1 column")', 1);
  literal(uploadCsv, "Failed to parse CSV", 't("Failed to parse CSV")', 1);
  jsx(uploadCsv, "Add items to dataset", 't("Add items to dataset")');
  replace(uploadCsv, "Add items to dataset by uploading a file, add items manually or via\n            our SDKs/API", '{t("Add items to dataset by uploading a file, add items manually or via our SDKs/API")}', { allowSourceKeys: ["Add items to dataset by uploading a file, add items manually or via our SDKs/API"] });

  const uploadCsvButton = "features/datasets/components/UploadDatasetCsvButton.tsx";
  hook(uploadCsvButton, "  const [open, setOpen] = useState(false);");
  jsx(uploadCsvButton, "Upload CSV", 't("Upload CSV")');

  const csvImport = "features/datasets/hooks/useCsvImport.ts";
  hook(csvImport, "export function useCsvImport(options: UseCsvImportOptions) {");
  literal(csvImport, "File too large", 't("File too large")', 1);
  literal(csvImport, "Maximum file size is 10MB", 't("Maximum file size is 10MB")', 1);
  context.replaceAll(csvImport, '"Failed to import all dataset items",', 't("Failed to import all dataset items"),', 2);
  replace(csvImport, "`Please try again starting from row ${processedCount + 1}.`,", 't("Please try again starting from row {row}.", { row: processedCount + 1 }),', { allowSourceKeys: ["Please try again starting from row {row}."] });

  const mediaUpload = "features/datasets/hooks/useDatasetItemMediaUpload.ts";
  hook(mediaUpload, "  datasetItemId: string;\n}) {");
  literal(mediaUpload, "Unsupported file type", 't("Unsupported file type")', 1);
  replace(mediaUpload, "`${file.type || \"Unknown type\"} is not supported for media uploads.`,", 't("{fileType} is not supported for media uploads.", { fileType: file.type || "Unknown type" }),', { allowSourceKeys: ["{fileType} is not supported for media uploads."] });
  literal(mediaUpload, "File too large", 't("File too large")', 1);
  replace(mediaUpload, "`Maximum file size is ${MAX_BROWSER_MEDIA_UPLOAD_SIZE_MB}MB`,", 't("Maximum file size is {size}MB", { size: MAX_BROWSER_MEDIA_UPLOAD_SIZE_MB }),', { allowSourceKeys: ["Maximum file size is {size}MB"] });
  literal(mediaUpload, "Media upload failed", 't("Media upload failed")', 1);
  literal(mediaUpload, "Please try again.", 't("Please try again.")', 1);
  replace(mediaUpload, "[projectId, datasetId, datasetItemId, getUploadUrl, markUploadComplete],", "[projectId, datasetId, datasetItemId, getUploadUrl, markUploadComplete, t],");

  const itemUtils = "features/datasets/utils/datasetItemUtils.ts";
  localeHook(itemUtils);
  replace(itemUtils, "export const stringifyDatasetItemData = (data: unknown): string => {", 'export const stringifyDatasetItemData = (data: unknown, t?: ReturnType<typeof useDesktopLocale>["t"]): string => {');
  literal(itemUtils, "Failed to stringify data", 't ? t("Failed to stringify data") : "Failed to stringify data"', 1);
  literal(itemUtils, "We are working on fixing this issue.", 't ? t("We are working on fixing this issue.") : "We are working on fixing this issue."', 1);
  for (const [file, calls] of [
    [editItem, ["datasetItem.input", "datasetItem.expectedOutput", "datasetItem.metadata"]],
    [versionedContent, ["itemAtVersion.input", "itemAtVersion.expectedOutput", "itemAtVersion.metadata"]],
    [viewModeContent, ["item.input", "item.expectedOutput", "item.metadata"]],
    [itemDiff, ["selectedVersion.input", "latestVersion.input", "selectedVersion.metadata", "latestVersion.metadata"]],
  ]) {
    for (const call of calls) replace(file, `stringifyDatasetItemData(${call})`, `stringifyDatasetItemData(${call}, t)`);
  }
  replace(itemDiff, "stringifyDatasetItemData(\n                    selectedVersion.expectedOutput,\n                  )", "stringifyDatasetItemData(\n                    selectedVersion.expectedOutput,\n                    t,\n                  )");
  replace(itemDiff, "stringifyDatasetItemData(\n                    latestVersion.expectedOutput,\n                  )", "stringifyDatasetItemData(\n                    latestVersion.expectedOutput,\n                    t,\n                  )");

  const activeCell = "features/datasets/contexts/ActiveCellProvider.tsx";
  replace(activeCell, "import { createContext, useContext, useState, type ReactNode } from \"react\";", "import { createContext, useContext, useRef, useState, type ReactNode } from \"react\";");
  replace(activeCell, "function createActiveCellStore() {", 'function createActiveCellStore(getT: () => ReturnType<typeof useDesktopLocale>["t"]) {');
  replace(activeCell, "      setActiveCell: (cell) => {\n        const { activeCell, hasCommentDraft } = get();", "      setActiveCell: (cell) => {\n        const t = getT();\n        const { activeCell, hasCommentDraft } = get();");
  property(activeCell, "title", "Please save or discard your comment before proceeding", 't("Please save or discard your comment before proceeding")');
  hook(activeCell, "export function ActiveCellProvider({ children }: { children: ReactNode }) {");
  replace(activeCell, "  const [store] = useState(createActiveCellStore);", "  const tRef = useRef(t);\n  tRef.current = t;\n  const [store] = useState(() => createActiveCellStore(() => tRef.current));");

  const searchRegistry = "features/datasets/constants/datasetItemsSearchRegistry.ts";
  localeHook(searchRegistry);
  replace(searchRegistry, "export const DATASET_ITEMS_FIELD_REGISTRY = fieldRegistryFromColumns(", 'export const createDatasetItemsFieldRegistry = (t: ReturnType<typeof useDesktopLocale>["t"]) => fieldRegistryFromColumns(');
  property(searchRegistry, "label", "Content", 't("Content")');
  property(searchRegistry, "description", "search input, expected output, and metadata", 't("search input, expected output, and metadata")');
  property(searchRegistry, "label", "Input", 't("Input")');
  property(searchRegistry, "description", "search input only", 't("search input only")');
  property(searchRegistry, "label", "Expected output", 't("Expected output")');
  property(searchRegistry, "description", "search expected output only", 't("search expected output only")');
  property(searchRegistry, "label", "All fields", 't("All fields")');
  property(searchRegistry, "description", "search item IDs, input, expected output, and metadata", 't("search item IDs, input, expected output, and metadata")');
  replace(itemsTable, 'DATASET_ITEMS_FIELD_REGISTRY } from "../constants/datasetItemsSearchRegistry";', 'createDatasetItemsFieldRegistry } from "../constants/datasetItemsSearchRegistry";');
  replace(itemsTable, "registry={DATASET_ITEMS_FIELD_REGISTRY}", "registry={createDatasetItemsFieldRegistry(t)}");

  const diffLabel = "features/datasets/components/DiffLabel.tsx";
  hook(diffLabel, "  plain?: boolean;\n}) {");
  literal(diffLabel, "Varies", 't("Varies")', 1);

  const addObservations = "features/batch-actions/components/AddObservationsToDatasetDialog/AddObservationsToDatasetDialog.tsx";
  hook(addObservations, "  props: AddObservationsToDatasetDialogProps,\n) {");
  literal(addObservations, "Failed to schedule action", 't("Failed to schedule action")', 1);
  replace(addObservations, '? "Create dataset"\n              : `Add ${count} observation${count === 1 ? "" : "s"} to dataset`}', '? t("Create dataset")\n              : t(count === 1 ? "Add {count} observation to dataset" : "Add {count} observations to dataset", { count })}', { allowSourceKeys: ["Add {count} observation to dataset", "Add {count} observations to dataset"] });
  replace(addObservations, '? "Create a dataset, then review the values to add."\n              : "Choose a dataset and review how each observation becomes a dataset item."}', '? t("Create a dataset, then review the values to add.")\n              : t("Choose a dataset and review how each observation becomes a dataset item.")}');

  const datasetMapping = "features/batch-actions/components/AddObservationsToDatasetDialog/DatasetMappingEditor.tsx";
  hook(datasetMapping, "}) {\n  const datasetId = useStore(store, (state) => state.datasetId);");
  replace(datasetMapping, "const fields = prepareDatasetMapping(mapping, observation, dataset);", "const fields = prepareDatasetMapping(mapping, observation, dataset, t);");
  jsx(datasetMapping, "Target dataset", 't("Target dataset")');
  attribute(datasetMapping, "aria-label", "Target dataset", 't("Target dataset")');
  attribute(datasetMapping, "placeholder", "Select dataset", 't("Select dataset")');
  property(datasetMapping, "placeholder", "Search datasets...", 't("Search datasets...")');
  attribute(datasetMapping, "emptyMessage", "No datasets found.", 't("No datasets found.")');
  jsx(datasetMapping, "Create dataset", 't("Create dataset")');
  replace(datasetMapping, "previewDescription={`Sample from the first selected observation. The same mappings apply to all ${count} observations.`}", 'previewDescription={t("Sample from the first selected observation. The same mappings apply to all {count} observations.", { count })}', { allowSourceKeys: ["Sample from the first selected observation. The same mappings apply to all {count} observations."] });
  jsx(datasetMapping, "Cancel", 't("Cancel")');
  replace(datasetMapping, "Add {count} observation{count === 1 ? \"\" : \"s\"}", '{t(count === 1 ? "Add {count} observation" : "Add {count} observations", { count })}', { allowSourceKeys: ["Add {count} observation", "Add {count} observations"] });
  hook(datasetMapping, "  onRetry: () => void;\n}) {");
  jsx(datasetMapping, "Preview could not be loaded.", 't("Preview could not be loaded.")');
  jsx(datasetMapping, "Try again", 't("Try again")');

  const mappingStep = "features/batch-actions/components/AddObservationsToDatasetDialog/MappingStep.tsx";
  hook(mappingStep, "}) {\n  function changeMode(mode: MappingMode) {");
  replace(mappingStep, "aria-label={`${field.label} mapping`}", 'aria-label={t("{fieldLabel} mapping", { fieldLabel: field.label })}', { allowSourceKeys: ["{fieldLabel} mapping"] });
  attribute(mappingStep, "placeholder", "Choose source", 't("Choose source")');
  replace(mappingStep, '{ value: "full", label: `Use observation ${field.sourceField}` },', '{ value: "full", label: t("Use observation {sourceField}", { sourceField: field.sourceField }) },', { allowSourceKeys: ["Use observation {sourceField}"] });
  property(mappingStep, "label", "Custom mapping", 't("Custom mapping")');
  property(mappingStep, "label", "Leave empty", 't("Leave empty")');

  const statusStep = "features/batch-actions/components/AddObservationsToDatasetDialog/StatusStep.tsx";
  hook(statusStep, "}: StatusStepProps) {");
  replace(statusStep, '{!isComplete && "Adding Observations to Dataset"}', '{!isComplete && t("Adding Observations to Dataset")}');
  replace(statusStep, '{isSuccess && "Successfully Added!"}', '{isSuccess && t("Successfully Added!")}');
  replace(statusStep, '{isComplete && !isSuccess && "Completed with Issues"}', '{isComplete && !isSuccess && t("Completed with Issues")}');
  replace(statusStep, "`Adding ${totalCount} observations to ${dataset.name}`", 't("Adding {count} observations to {datasetName}", { count: totalCount, datasetName: dataset.name })', { allowSourceKeys: ["Adding {count} observations to {datasetName}"] });
  replace(statusStep, "`${processedCount} observations have been added to ${dataset.name}`", 't("{count} observations have been added to {datasetName}", { count: processedCount, datasetName: dataset.name })', { allowSourceKeys: ["{count} observations have been added to {datasetName}"] });
  replace(statusStep, "`${processedCount} observations added, ${failedCount} failed`", 't("{processed} observations added, {failed} failed", { processed: processedCount, failed: failedCount })', { allowSourceKeys: ["{processed} observations added, {failed} failed"] });
  replace(statusStep, "You can safely close this dialog. The action is running in the\n              background and you can track its progress in the", '{t("You can safely close this dialog. The action is running in the background and you can track its progress in the")}', { allowSourceKeys: ["You can safely close this dialog. The action is running in the background and you can track its progress in the"] });
  jsx(statusStep, "batch actions table", 't("batch actions table")');
  replace(statusStep, '{isComplete ? "Results" : "Progress"}', '{isComplete ? t("Results") : t("Progress")}');
  replace(statusStep, "{processedCount} of {totalCount} processed", '{t("{processed} of {total} processed", { processed: processedCount, total: totalCount })}', { allowSourceKeys: ["{processed} of {total} processed"] });
  jsx(statusStep, "Processed", 't("Processed")');
  jsx(statusStep, "Failed", 't("Failed")');
  jsx(statusStep, "Successfully processed", 't("Successfully processed")');
  jsx(statusStep, "Error Summary:", 't("Error Summary:")');
  jsx(statusStep, "Close", 't("Close")');
  jsx(statusStep, "Go to Dataset", 't("Go to Dataset")');

  const customMapping = "features/batch-actions/components/AddObservationsToDatasetDialog/components/CustomMappingEditor.tsx";
  hook(customMapping, "}: CustomMappingEditorProps) {");
  jsx(customMapping, "Target", 't("Target")');
  attribute(customMapping, "label", "Root", 't("Root")');
  attribute(customMapping, "label", "Key-value map", 't("Key-value map")');
  jsx(customMapping, "Source", 't("Source")');
  jsx(customMapping, "JSONPath", 't("JSONPath")');
  jsx(customMapping, "Start with $. to use a JSONPath (e.g., $.field)", 't("Start with $. to use a JSONPath (e.g., $.field)")');
  jsx(customMapping, "Key-value mappings", 't("Key-value mappings")');
  replace(customMapping, "Build an object with custom keys. Values starting with $ are treated\n            as JSONPaths.", '{t("Build an object with custom keys. Values starting with $ are treated as JSONPaths.")}', { allowSourceKeys: ["Build an object with custom keys. Values starting with $ are treated as JSONPaths."] });
  jsx(customMapping, "Add field", 't("Add field")');
  hook(customMapping, "}: KeyValueEntryRowProps) {");
  replace(customMapping, ">\n            Key\n            {isRequired", '>{t("Key")}\n            {isRequired');
  jsx(customMapping, "(from schema)", 't("(from schema)")');
  replace(customMapping, '? "Required schema field cannot be removed"\n                : "Remove field"', '? t("Required schema field cannot be removed")\n                : t("Remove field")');
  attribute(customMapping, "placeholder", "literal value", 't("literal value")');
  replace(customMapping, ">\n            Value {!isPath && \"(literal)\"}", '>\n            {t("Value")} {!isPath && t("(literal)")}');

  const jsonPathInput = "features/batch-actions/components/AddObservationsToDatasetDialog/components/JsonPathInput.tsx";
  hook(jsonPathInput, "}: JsonPathInputProps) {");
  literal(jsonPathInput, "Invalid JSONPath", 't("Invalid JSONPath")', 1);
  replace(jsonPathInput, "[onChange, parsedSourceData],", "[onChange, parsedSourceData, t],");
  jsx(jsonPathInput, "No match found in source data", 't("No match found in source data")');

  const sourceSelector = "features/batch-actions/components/AddObservationsToDatasetDialog/components/SourceFieldSelector.tsx";
  hook(sourceSelector, "}: SourceFieldSelectorProps) {");
  jsx(sourceSelector, "Input", 't("Input")');
  jsx(sourceSelector, "Output", 't("Output")');
  jsx(sourceSelector, "Metadata", 't("Metadata")');

  const submitBatch = "features/batch-actions/components/AddObservationsToDatasetDialog/submitDatasetBatch.ts";
  localeHook(submitBatch);
  replace(submitBatch, "  onSuccess,\n}: {", "  onSuccess,\n  t,\n}: {");
  replace(submitBatch, "  onSuccess: () => void;\n}) {", '  onSuccess: () => void;\n  t: ReturnType<typeof useDesktopLocale>["t"];\n}) {');
  replace(submitBatch, "prepareDatasetMapping(mapping, observation, dataset)", "prepareDatasetMapping(mapping, observation, dataset, t)");
  replace(addObservations, "                onSuccess: props.onSuccess,\n              })", "                onSuccess: props.onSuccess,\n                t,\n              })");

  const prepareMapping = "features/batch-actions/components/AddObservationsToDatasetDialog/prepareDatasetMapping.ts";
  localeHook(prepareMapping);
  replace(prepareMapping, "  dataset: DatasetInfo | null,\n): PreparedMappingField[] {", '  dataset: DatasetInfo | null,\n  t: ReturnType<typeof useDesktopLocale>["t"],\n): PreparedMappingField[] {');
  property(prepareMapping, "label", "Input", 't("Input")');
  property(prepareMapping, "label", "Expected output", 't("Expected output")');
  property(prepareMapping, "label", "Metadata", 't("Metadata")');
  replace(prepareMapping, "(error) => `Invalid JSONPath “${error.jsonPath}”: ${error.message}`,", '(error) => t("Invalid JSONPath “{jsonPath}”: {message}", { jsonPath: error.jsonPath, message: error.message }),', { allowSourceKeys: ["Invalid JSONPath “{jsonPath}”: {message}"] });
  replace(prepareMapping, "`“${miss.jsonPath}” did not match this observation. Items without a matching value will be skipped.`,", 't("“{jsonPath}” did not match this observation. Items without a matching value will be skipped.", { jsonPath: miss.jsonPath }),', { allowSourceKeys: ["“{jsonPath}” did not match this observation. Items without a matching value will be skipped."] });
  replace(prepareMapping, "(error) => `${error.path || \"Value\"}: ${error.message}`,", '(error) => t("{path}: {message}", { path: error.path || t("Value"), message: error.message }),', { allowSourceKeys: ["{path}: {message}"] });
  literal(prepareMapping, "The dataset schema could not be validated.", 't("The dataset schema could not be validated.")', 1);

  const versionWarning = "features/datasets/components/DatasetVersionWarningBanner.tsx";
  hook(versionWarning, "}: DatasetVersionWarningBannerProps) {");
  replace(versionWarning, '  const { t } = useDesktopLocale("datasets");', '  const { t, formatDate } = useDesktopLocale("datasets");');
  replace(versionWarning, '{format(selectedVersion, "MMM d, yyyy \'at\' h:mm a")}', '{formatDate(selectedVersion, { year: "numeric", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}');
  replace(versionWarning, "Viewing version from{\" \"}", '{t("Viewing version from")}{" "}');
  jsx(versionWarning, "Return to latest", 't("Return to latest")');
  replace(versionWarning, "            {totalChanges} change{totalChanges !== 1 ? \"s\" : \"\"} since this\n            version,\n            {changeCounts.upserts > 0 &&\n              ` ${changeCounts.upserts} upsert${changeCounts.upserts !== 1 ? \"s\" : \"\"}`}\n            {changeCounts.deletes > 0 &&\n              ` ${changeCounts.deletes} delete${changeCounts.deletes !== 1 ? \"s\" : \"\"}`}", '            {totalChanges === 1 ? t("{count} change since this version", { count: totalChanges }) : t("{count} changes since this version", { count: totalChanges })}\n            {changeCounts.upserts > 0 &&\n              ` ${changeCounts.upserts === 1 ? t("{count} upsert", { count: changeCounts.upserts }) : t("{count} upserts", { count: changeCounts.upserts })}`}\n            {changeCounts.deletes > 0 &&\n              ` ${changeCounts.deletes === 1 ? t("{count} delete", { count: changeCounts.deletes }) : t("{count} deletes", { count: changeCounts.deletes })}`}', { allowSourceKeys: ["{count} change since this version", "{count} changes since this version", "{count} upsert", "{count} upserts", "{count} delete", "{count} deletes"] });
}
