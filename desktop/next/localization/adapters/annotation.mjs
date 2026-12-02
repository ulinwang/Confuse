const domain = "annotation";

function addLocale(localeHook, replace, file, anchor, helpers = "t") {
  localeHook(file);
  replace(file, anchor, `  const { ${helpers} } = useDesktopLocale("${domain}");\n${anchor}`);
}

export function adapt(context) {
  instrumentQueuesPage(context);
  instrumentQueuesTable(context);
  instrumentQueueForm(context);
  instrumentAssignments(context);
  instrumentQueueItemsPage(context);
  instrumentQueueItemsTable(context);
  instrumentSetup(context);
  instrumentQueueDetails(context);
  instrumentScoreConfigEditor(context);
  instrumentSessionViewSettings(context);
  instrumentSetupController(context);
  instrumentFormController(context);
  instrumentSubmenu(context);
  instrumentAddTracesDialog(context);
  instrumentDeleteQueue(context);
  instrumentProcessingPage(context);
  instrumentObjectNotFound(context);
  instrumentTraceProcessor(context);
  instrumentSessionProcessor(context);
  instrumentOutputCorrections(context);
  instrumentDrawer(context);
  instrumentRunState(context);
}

function instrumentQueuesPage({ localeHook, replace }) {
  const file = "features/annotation-queues/pages/AnnotationQueues.tsx";
  addLocale(localeHook, replace, file, "  const router = useRouter();");
  replace(file, 'title: "Annotation Queues"', 'title: t("Annotation Queues")');
  replace(file,
    '                "Annotation queues are used to manage scoring workflows for your LLM projects. See docs to learn more.",',
    '                t("Annotation queues are used to manage scoring workflows for your LLM projects. See docs to learn more."),');
  replace(file, '<span className="ml-1 text-sm font-normal">New queue</span>',
    '<span className="ml-1 text-sm font-normal">{t("New queue")}</span>');
}

function instrumentQueuesTable({ localeHook, replace, replaceAll }) {
  const file = "features/annotation-queues/components/AnnotationQueuesTable.tsx";
  localeHook(file);
  replace(file, "export function AnnotationQueuesTable({ projectId }: { projectId: string }) {",
    `export function AnnotationQueuesTable({ projectId }: { projectId: string }) {\n  const { t, formatDate } = useDesktopLocale("${domain}");`);
  for (const [before, after] of [
    ['header: "Name"', 'header: t("Name")'],
    ['header: "Description"', 'header: t("Description")'],
    ['header: "Completed Items"', 'header: t("Completed Items")'],
    ['header: "Pending Items"', 'header: t("Pending Items")'],
    ['header: "Score Configs"', 'header: t("Score Configs")'],
    ['header: "Created"', 'header: t("Created")'],
    ['header: "Process"', 'header: t("Process")'],
    ['header: "Actions"', 'header: t("Actions")'],
  ]) {
    replace(file, before, after);
  }
  replaceAll(file, '<span className="text-xs">Process queue</span>',
    '<span className="text-xs">{t("Process queue")}</span>', 2);
  replace(file, "createdAt: item.createdAt.toLocaleString(),",
    'createdAt: formatDate(item.createdAt, { year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" }),');
}

function instrumentQueueForm({ localeHook, replace }) {
  const file = "features/annotation-queues/components/AnnotationQueueFormDialogContent.tsx";
  localeHook(file);
  replace(file,
    'const queueFormSchema = CreateQueueWithAssignmentsData.extend({\n  scoreConfigIds: z\n    .array(z.string())\n    .min(1, "Add or create at least one score config."),\n});',
    'const queueFormSchema = (t: ReturnType<typeof useDesktopLocale>["t"]) =>\n  CreateQueueWithAssignmentsData.extend({\n    scoreConfigIds: z\n      .array(z.string())\n      .min(1, t("Add or create at least one score config.")),\n  });');
  replace(file, "  const formId = useId();", `  const { t } = useDesktopLocale("${domain}");\n  const formId = useId();`);
  replace(file, "        ? queueFormSchema", "        ? queueFormSchema(t)");
  replace(file, 'message: "Queue name already exists."', 'message: t("Queue name already exists.")');
  replace(file, 'title={mode === "edit" ? "Queue settings" : "New annotation queue"}',
    'title={mode === "edit" ? t("Queue settings") : t("New annotation queue")}');
  replace(file, 'name="name" label="Name"', 'name="name" label={t("Name")}');
  replace(file, 'label="Description (optional)"', 'label={t("Description (optional)")}');
  replace(file, 'placeholder="Add description..."', 'placeholder={t("Add description...")}');
  replace(file, 'label="Score configs"', 'label={t("Score configs")}');
  replace(file, 'description="Choose the fields annotators will fill in."',
    'description={t("Choose the fields annotators will fill in.")}');
  replace(file, "                      User assignments\n", "                      {t(\"User assignments\")}\n");
}

function instrumentAssignments({ localeHook, replace }) {
  const component = "features/annotation-queues/components/UserAssignmentSection.tsx";
  addLocale(localeHook, replace, component, "  const containerRef = useRef<HTMLDivElement>(null);");
  replace(component, 'aria-label="Users to assign"', 'aria-label={t("Users to assign")}');
  replace(component, 'placeholder: "Search users to add..."', 'placeholder: t("Search users to add...")');
  replace(component, 'loading={isLoading ? { message: "Loading users..." } : undefined}',
    'loading={isLoading ? { message: t("Loading users...") } : undefined}');
  replace(component, 'placeholder="Search users to add..."', 'placeholder={t("Search users to add...")}');
  replace(component, 'emptyMessage="No users found."', 'emptyMessage={t("No users found.")}');
  replace(component, "          More results available, refine your search.\n", "          {t(\"More results available, refine your search.\")}\n");
  replace(component, "            Assigned to ({totalAssignedUsers})\n",
    "            {t(\"Assigned to ({count})\", { count: totalAssignedUsers })}\n",
    { allowSourceKeys: ["Assigned to ({count})"] });
  replace(component, 'const userName = user.name || "Unnamed User";', 'const userName = user.name || t("Unnamed User");');
  replace(component, '                      onClick={() => onRemove(user.id)}\n',
    '                      onClick={() => onRemove(user.id)}\n                      aria-label={t("Remove {name} from queue", { name: userName })}\n',
    { allowSourceKeys: ["Remove {name} from queue"] });
  replace(component,
    '                    {totalAssignedUsers - assignedUsers.length} more assigned\n                    users\n',
    '                    {t({\n                      key: "{count} more assigned users",\n                      one: "{count} more assigned user",\n                      other: "{count} more assigned users",\n                    }, { count: totalAssignedUsers - assignedUsers.length })}\n',
    { allowSourceKeys: ["{count} more assigned users"] });

  const hook = "features/annotation-queues/hooks/useQueueUserAssignments.ts";
  addLocale(localeHook, replace, hook, "  const canRead = useHasProjectAccess({");
  replace(hook, 'title: "Removed assignment"', 'title: t("Removed assignment")');
  replace(hook, 'description: "User removed from queue successfully"',
    'description: t("User removed from queue successfully")');
}

function instrumentQueueItemsPage({ localeHook, replace, replaceAll }) {
  const file = "features/annotation-queues/pages/QueueItems.tsx";
  addLocale(localeHook, replace, file, "  const [mobileSetupOpen, setMobileSetupOpen] = useState(false);");
  replace(file, 'name: "Annotation Queues"', 'name: t("Annotation Queues")');
  replaceAll(file, 'text="Process queue"', 'text={t("Process queue")}', 2);
  replace(file, 'mobileTitle="Queue setup"', 'mobileTitle={t("Queue setup")}');
  replace(file, '<span className="text-sm font-bold">Queue setup</span>',
    '<span className="text-sm font-bold">{t("Queue setup")}</span>');
}

function instrumentQueueItemsTable({ localeHook, replace }) {
  const file = "features/annotation-queues/components/AnnotationQueueItemsTable.tsx";
  localeHook(file);
  replace(file, "  const utils = api.useUtils();", `  const { t, rich } = useDesktopLocale("${domain}");\n  const utils = api.useUtils();`);
  replace(file, "  const { isV4 } = useReadPath();", `  const { t, enumLabel, formatDate } = useDesktopLocale("${domain}");\n  const { isV4 } = useReadPath();`);
  replace(file, 'title: "Delete"', 'title: t("Delete")');
  replace(file, ': { reason: "Missing permission to delete queue items" }',
    ': { reason: t("Missing permission to delete queue items") }');
  replace(file, "            Actions ({selectedItemIds.length} selected)\n",
    "            {t(\"Actions ({count} selected)\", { count: selectedItemIds.length })}\n",
    { allowSourceKeys: ["Actions ({count} selected)"] });
  replace(file, "<DialogTitle>Delete queue items</DialogTitle>",
    "<DialogTitle>{t(\"Delete queue items\")}</DialogTitle>");
  replace(file,
    '              This action cannot be undone and removes the selected annotation\n              queue item(s), but\n              <strong> does not delete associated scores.</strong>',
    '              {rich("This action cannot be undone and removes the selected annotation queue item(s), but {notDeleted}", {\n                notDeleted: <strong>{t("does not delete associated scores.")}</strong>,\n              })}',
    { allowSourceKeys: ["This action cannot be undone and removes the selected annotation queue item(s), but {notDeleted}", "does not delete associated scores."] });
  replace(file, "              Delete {selectedItemIds.length} item(s)\n",
    '              {t({\n                key: "Delete {count} item(s)",\n                one: "Delete {count} item",\n                other: "Delete {count} items",\n              }, { count: selectedItemIds.length })}\n',
    { allowSourceKeys: ["Delete {count} item(s)"] });
  replace(file, 'aria-label="Select all"', 'aria-label={t("Select all")}');
  replace(file, 'aria-label="Select row"', 'aria-label={t("Select row")}');
  for (const [before, after] of [
    ['header: "Id"', 'header: t("Id")'],
    ['header: "Type"', 'header: t("Type")'],
    ['header: "Source"', 'header: t("Source")'],
    ['header: "Source ID"', 'header: t("Source ID")'],
    ['header: "Status"', 'header: t("Status")'],
    ['header: "Completed At"', 'header: t("Completed At")'],
    ['header: "Completed by"', 'header: t("Completed by")'],
  ]) {
    replace(file, before, after);
  }
  replace(file,
    '        return <span className="capitalize">{objectType.toLowerCase()}</span>;',
    '        return (\n          <span className="capitalize">\n            {enumLabel(objectType, {\n              TRACE: "trace",\n              OBSERVATION: "observation",\n              SESSION: "session",\n            })}\n          </span>\n        );');
  replace(file, '          "Link to the source trace, observation or session based on which this item was added",',
    '          t("Link to the source trace, observation or session based on which this item was added"),');
  replace(file, 'value: `Observation: ${rowData.source.observationId}`',
    'value: t("Observation: {id}", { id: rowData.source.observationId })',
    { allowSourceKeys: ["Observation: {id}"] });
  replace(file, 'value: `Trace: ${rowData.source.traceId}`',
    'value: t("Trace: {id}", { id: rowData.source.traceId })',
    { allowSourceKeys: ["Trace: {id}"] });
  replace(file, 'value: `Session: ${rowData.source.sessionId}`',
    'value: t("Session: {id}", { id: rowData.source.sessionId })',
    { allowSourceKeys: ["Session: {id}"] });
  replace(file, 'completedAt: item.completedAt?.toLocaleString() ?? "",',
    'completedAt: item.completedAt ? formatDate(item.completedAt, { year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" }) : "",');
  replace(file,
    '            "Add traces and/or observations to your annotation queue to have them annotated by your team across predefined dimensions.",',
    '            t("Add traces and/or observations to your annotation queue to have them annotated by your team across predefined dimensions."),');
}

function instrumentSetup({ localeHook, replace }) {
  const file = "features/annotation-queues/components/AnnotationQueueSetupForm.tsx";
  addLocale(localeHook, replace, file, "  const formId = useId();");
  replace(file, 'message: "Queue name already exists."', 'message: t("Queue name already exists.")');
  replace(file, 'aria-label="Queue setup"', 'aria-label={t("Queue setup")}');
  replace(file, '<Tabs.Trigger value="settings">Settings</Tabs.Trigger>',
    '<Tabs.Trigger value="settings">{t("Settings")}</Tabs.Trigger>');
  replace(file, '<Tabs.Trigger value="annotation">Annotation panel</Tabs.Trigger>',
    '<Tabs.Trigger value="annotation">{t("Annotation panel")}</Tabs.Trigger>');
  replace(file, 'name="name" label="Name"', 'name="name" label={t("Name")}');
  replace(file, 'label="Description (optional)"', 'label={t("Description (optional)")}');
  replace(file, "                      User assignment\n", "                      {t(\"User assignment\")}\n");
  replace(file, 'aria-label="Queue score configs"', 'aria-label={t("Queue score configs")}');
  replace(file,
    '                  Choose and arrange the score configs annotators fill out for\n                  items in this queue.\n',
    '                  {t("Choose and arrange the score configs annotators fill out for items in this queue.")}\n',
    { allowSourceKeys: ["Choose and arrange the score configs annotators fill out for items in this queue."] });
  replace(file, "                    Add at least one score config before saving.\n",
    "                    {t(\"Add at least one score config before saving.\")}\n");
  replace(file, "            Could not save queue setup. Your changes are still here. Try again.\n",
    "            {t(\"Could not save queue setup. Your changes are still here. Try again.\")}\n");
  replace(file, 'text="Save changes"', 'text={t("Save changes")}');
  replace(file, 'text="Discard"', 'text={t("Discard")}');
}

function instrumentQueueDetails({ localeHook, replace }) {
  const file = "features/annotation-queues/components/AnnotationQueueDetails.tsx";
  localeHook(file);
  replace(file, "function describeScoreField(config: ScoreField): string {",
    'function describeScoreField(\n  config: ScoreField,\n  t: ReturnType<typeof useDesktopLocale>["t"],\n): string {');
  replace(file, 'return `Numeric · ${config.minValue} to ${config.maxValue}`;',
    'return t("Numeric · {min} to {max}", { min: config.minValue, max: config.maxValue });',
    { allowSourceKeys: ["Numeric · {min} to {max}"] });
  replace(file, 'if (config.minValue != null) return `Numeric · ≥ ${config.minValue}`;',
    'if (config.minValue != null) return t("Numeric · ≥ {min}", { min: config.minValue });',
    { allowSourceKeys: ["Numeric · ≥ {min}"] });
  replace(file, 'if (config.maxValue != null) return `Numeric · ≤ ${config.maxValue}`;',
    'if (config.maxValue != null) return t("Numeric · ≤ {max}", { max: config.maxValue });',
    { allowSourceKeys: ["Numeric · ≤ {max}"] });
  replace(file, 'return "Numeric";', 'return t("Numeric");');
  replace(file, 'return `Categorical · ${count} option${count === 1 ? "" : "s"}`;',
    'return t({\n        key: "Categorical · {count} options",\n        one: "Categorical · {count} option",\n        other: "Categorical · {count} options",\n      }, { count });',
    { allowSourceKeys: ["Categorical · {count} options"] });
  replace(file, 'return "Boolean · True / False";', 'return t("Boolean · True / False");');
  replace(file, 'return "Text";', 'return t("Text");');
  replace(file, "  const [search, setSearch] = useState(\"\");", `  const { t } = useDesktopLocale("${domain}");\n  const [search, setSearch] = useState("");`);
  replace(file, "<h3 className=\"text-xs font-bold\">Description</h3>",
    "<h3 className=\"text-xs font-bold\">{t(\"Description\")}</h3>");
  replace(file, 'aria-label="Queue score configs"', 'aria-label={t("Queue score configs")}');
  replace(file, "<h3 className=\"text-xs font-bold\">Score configs</h3>",
    "<h3 className=\"text-xs font-bold\">{t(\"Score configs\")}</h3>");
  replace(file, 'placeholder="Find a score config..."', 'placeholder={t("Find a score config...")}');
  replace(file, 'aria-label="Queue score config order"', 'aria-label={t("Queue score config order")}');
  replace(file, "                describeScoreField(config),", "                describeScoreField(config, t),");
  replace(file, '<Badge text="Archived" size="sm" />', '<Badge text={t("Archived")} size="sm" />');
  replace(file, "              No matching score configs.\n", "              {t(\"No matching score configs.\")}\n");
}

function instrumentSessionViewSettings({ localeHook, replace }) {
  const file = "features/annotation-queues/components/AnnotationQueueSessionViewSettings/AnnotationQueueSessionViewSettings.tsx";
  addLocale(localeHook, replace, file, "  const selectedView =");
  replace(file, "<Accordion.Trigger size=\"sm\">Session view</Accordion.Trigger>",
    "<Accordion.Trigger size=\"sm\">{t(\"Session view\")}</Accordion.Trigger>");
  replace(file,
    '              Choose a project view for everyone annotating this queue. Private\n              views cannot be used by queues.\n',
    '              {t("Choose a project view for everyone annotating this queue. Private views cannot be used by queues.")}\n',
    { allowSourceKeys: ["Choose a project view for everyone annotating this queue. Private views cannot be used by queues."] });
  replace(file, "                You don&apos;t have permission to choose saved views.\n",
    "                {t(\"You don't have permission to choose saved views.\")}\n",
    { allowSourceKeys: ["You don't have permission to choose saved views."] });
  replace(file, "                  Could not load saved views.\n", "                  {t(\"Could not load saved views.\")}\n");
  replace(file, 'text="Retry"', 'text={t("Retry")}');
  replace(file, 'aria-label="Session view"', 'aria-label={t("Session view")}');
  replace(file, 'placeholder="Select a session view"', 'placeholder={t("Select a session view")}');
  replace(file, '{ value: "default", label: "Default session view" }',
    '{ value: "default", label: t("Default session view") }');
  replace(file, "                  Changes to this saved view apply everywhere it is used.\n",
    "                  {t(\"Changes to this saved view apply everywhere it is used.\")}\n");
  replace(file, 'text="Create view"', 'text={t("Create view")}');
  replace(file, 'text="Edit view"', 'text={t("Edit view")}');
}

function instrumentScoreConfigEditor({ localeHook, replace }) {
  const file = "features/annotation-queues/components/AnnotationQueueScoreConfigEditor.tsx";
  addLocale(localeHook, replace, file, "  const configsById = new Map(");
  replace(file, 'title="Remove score configs from queue?"', 'title={t("Remove score configs from queue?")}');
  replace(file,
    'text="After saving, reopened items, including completed items, will no longer show these fields. Historical scores and completion status stay unchanged. The project-wide score configs are kept."',
    'text={t("After saving, reopened items, including completed items, will no longer show these fields. Historical scores and completion status stay unchanged. The project-wide score configs are kept.")}');
  replace(file, 'confirmLabel="Remove from queue"', 'confirmLabel={t("Remove from queue")}');
  replace(file, 'search={{ placeholder: "Search scores..." }}', 'search={{ placeholder: t("Search scores...") }}');
  replace(file, 'title: "Add score config"', 'title: t("Add score config")');
  replace(file, "                    Add score\n", "                    {t(\"Add score\")}\n");
  replace(file,
    '<Tooltip label="Score configs define the fields annotators see. Adding or removing fields applies when items are reopened, including completed items. Historical scores and completion status stay unchanged. Editing a score config changes its project-wide definition for future scoring wherever it is used.">',
    '<Tooltip label={t("Score configs define the fields annotators see. Adding or removing fields applies when items are reopened, including completed items. Historical scores and completion status stay unchanged. Editing a score config changes its project-wide definition for future scoring wherever it is used.")}>');
  replace(file, 'label="About queue score configs"', 'label={t("About queue score configs")}');
  replace(file, 'aria-label="Selected score configs"', 'aria-label={t("Selected score configs")}');
  replace(file, '<Badge text="Archived" />', '<Badge text={t("Archived")} />');
  replace(file, 'label={`Edit score config ${name}`}', 'label={t("Edit score config {name}", { name })}',
    { allowSourceKeys: ["Edit score config {name}"] });
  replace(file, '                                "Edit project-wide score config"',
    '                                t("Edit project-wide score config")');
  replace(file, 'label={`Remove ${name} from queue`}', 'label={t("Remove {name} from queue", { name })}',
    { allowSourceKeys: ["Remove {name} from queue"] });
  replace(file, 'title="Remove from queue"', 'title={t("Remove from queue")}');
  replace(file, "  const categories = config.categories ?? [];",
    `  const { t } = useDesktopLocale("${domain}");\n  const categories = config.categories ?? [];`);
  replace(file, 'placeholder="Enter free form text..."', 'placeholder={t("Enter free form text...")}');
  replace(file, 'placeholder="Select category"', 'placeholder={t("Select category")}');
}

function instrumentSetupController({ localeHook, replace }) {
  const file = "features/annotation-queues/components/ConnectedAnnotationQueueSetupController.tsx";
  addLocale(localeHook, replace, file, "  const canEdit = useHasProjectAccess({");
  replace(file, '<p role="alert">Could not load queue setup.</p>', '<p role="alert">{t("Could not load queue setup.")}</p>');
  replace(file, 'text="Retry"', 'text={t("Retry")}');
}

function instrumentFormController({ localeHook, replace }) {
  const file = "features/annotation-queues/components/ConnectedAnnotationQueueFormDialogController.tsx";
  localeHook(file);
  replace(file, "  const { projectId, onSuccess, mode, children } = props;",
    `  const { t } = useDesktopLocale("${domain}");\n  const { projectId, onSuccess, mode, children } = props;`);
  replace(file,
    '    : { reason: `You don\'t have permission to ${mode} annotation queues.` };',
    '    : {\n        reason:\n          mode === "edit"\n            ? t("You don\'t have permission to edit annotation queues.")\n            : t("You don\'t have permission to create annotation queues."),\n      };',
    { allowSourceKeys: ["You don't have permission to edit annotation queues.", "You don't have permission to create annotation queues."] });
  replace(file, "  const [createdQueueId, setCreatedQueueId] = useState<string>();",
    `  const { t } = useDesktopLocale("${domain}");\n  const [createdQueueId, setCreatedQueueId] = useState<string>();`);
  replace(file, '          "Operation failed",\n          "Failed to create or update queue or assign users. Please try again.",',
    '          t("Operation failed"),\n          t("Failed to create or update queue or assign users. Please try again."),');
  replace(file, "      mode,\n      utils.annotationQueueAssignments,", "      mode,\n      t,\n      utils.annotationQueueAssignments,");
  replace(file, 'title={mode === "edit" ? "Queue settings" : "New annotation queue"}',
    'title={mode === "edit" ? t("Queue settings") : t("New annotation queue")}');
  replace(file, 'submitLabel={mode === "edit" ? "Save queue" : "Create queue"}',
    'submitLabel={mode === "edit" ? t("Save queue") : t("Create queue")}');
}

function instrumentSubmenu({ localeHook, replace }) {
  const file = "features/annotation-queues/components/ConnectedAnnotationQueueSubmenuItemController.tsx";
  localeHook(file);
  replace(file, "  const { projectId, objectId, objectType, analyticsData } = props;",
    `  const { t } = useDesktopLocale("${domain}");\n  const { projectId, objectId, objectType, analyticsData } = props;`);
  replace(file, 'title="Remove from annotation queue"', 'title={t("Remove from annotation queue")}');
  replace(file, '            `Are you sure you want to remove this item from the queue "${queueName}"?`',
    '            t("Are you sure you want to remove this item from the queue \\"{name}\\"?", { name: queueName })',
    { allowSourceKeys: ['Are you sure you want to remove this item from the queue "{name}"?'] });
  replace(file, 'confirmLabel="Remove"', 'confirmLabel={t("Remove")}');
  replace(file, "  const capture = usePostHogClientCapture();\n  const session = useSession();",
    `  const { t } = useDesktopLocale("${domain}");\n  const capture = usePostHogClientCapture();\n  const session = useSession();`);
  replace(file, 'title: "Annotation queue"', 'title: t("Annotation queue")');
  replace(file, 'search: { placeholder: "Search annotation queues…" }',
    'search: { placeholder: t("Search annotation queues…") }');
  replace(file, '                ? "You don\'t have permission to add items to annotation queues."\n                : "Annotation queues are loading.",',
    '                ? t("You don\'t have permission to add items to annotation queues.")\n                : t("Annotation queues are loading."),');
  replace(file, 'title: "No queues defined"', 'title: t("No queues defined")');
  replace(file, 'reason: "No annotation queues are defined."', 'reason: t("No annotation queues are defined.")');
  replace(file, 'title: "Create new queue"', 'title: t("Create new queue")');
  replace(file, "      queuesAreLoading,\n    ],", "      queuesAreLoading,\n      t,\n    ],");
}

function instrumentAddTracesDialog({ localeHook, replace }) {
  const file = "features/annotation-queues/components/AddTracesToAnnotationQueueSelectDialogContent.tsx";
  addLocale(localeHook, replace, file, "  const [isSubmitting, setIsSubmitting] = useState(false);");
  replace(file, "<DialogTitle>Add to Annotation Queue</DialogTitle>",
    "<DialogTitle>{t(\"Add to Annotation Queue\")}</DialogTitle>");
  replace(file, "                Create new queue\n", "                {t(\"Create new queue\")}\n");
  replace(file, '                        isQueueOptionsLoading ? "Loading..." : "Select..."',
    '                        isQueueOptionsLoading ? t("Loading...") : t("Select...")');
  replace(file, "                  Batch action is in progress, please wait.\n",
    "                  {t(\"Batch action is in progress, please wait.\")}\n");
  replace(file, "              Confirm\n", "              {t(\"Confirm\")}\n");
}

function instrumentDeleteQueue({ localeHook, replace }) {
  const file = "features/annotation-queues/components/DeleteAnnotationQueueButton.tsx";
  addLocale(localeHook, replace, file, "  const utils = api.useUtils();");
  replace(file, 'title="Delete"', 'title={t("Delete")}');
  replace(file, 'aria-label="delete"', 'aria-label={t("delete")}');
  replace(file,
    'customDeletePrompt="This action cannot be undone and removes queue items attached to this queue. Scores added while annotating in this queue will not be deleted."',
    'customDeletePrompt={t("This action cannot be undone and removes queue items attached to this queue. Scores added while annotating in this queue will not be deleted.")}');
  replace(file, 'entityToDeleteName="annotation queue"', 'entityToDeleteName={t("annotation queue")}');
}

function instrumentProcessingPage({ localeHook, replace, replaceAll }) {
  const file = "features/annotation-queues/components/AnnotationQueueItemPage.tsx";
  localeHook(file);
  replace(file, "  const router = useRouter();\n  const runId = useId();",
    `  const { t } = useDesktopLocale("${domain}");\n  const router = useRouter();\n  const runId = useId();`);
  replace(file, "<p>Unable to load the annotation queue.</p>", "<p>{t(\"Unable to load the annotation queue.\")}</p>");
  replace(file, "<Button onClick={() => bootstrap.refetch()}>Try again</Button>",
    "<Button onClick={() => bootstrap.refetch()}>{t(\"Try again\")}</Button>");
  replace(file, "  const {\n    history,", `  const { t, rich } = useDesktopLocale("${domain}");\n  const {\n    history,`);
  replace(file, 'title="All queue items processed"', 'title={t("All queue items processed")}');
  replace(file, 'description="There are no more items left to annotate."',
    'description={t("There are no more items left to annotate.")}');
  replace(file,
    '            Item has been <strong>deleted from annotation queue</strong>.\n            Previously added scores and underlying reference trace are\n            unaffected by this action.\n',
    '            {rich("Item has been {deleted}. Previously added scores and underlying reference trace are unaffected by this action.", {\n              deleted: <strong>{t("deleted from annotation queue")}</strong>,\n            })}\n',
    { allowSourceKeys: ["Item has been {deleted}. Previously added scores and underlying reference trace are unaffected by this action.", "deleted from annotation queue"] });
  replace(file, "            Try again\n", "            {t(\"Try again\")}\n");
  replace(file, "          <p>{error.message}</p>",
    '          <p>\n            {error.code === "score-save"\n              ? t("Could not complete this item. {detail} Try again.", { detail: error.detail ?? "" })\n              : error.code === "refresh"\n                ? t("Item completed, but the queue could not refresh. Try again to continue.")\n                : error.code === "complete"\n                  ? t("Could not complete this item. Try again.")\n                  : t("Could not open the queue item. Try again.")}\n          </p>',
    { allowSourceKeys: [
      "Could not complete this item. {detail} Try again.",
      "Item completed, but the queue could not refresh. Try again to continue.",
      "Could not complete this item. Try again.",
      "Could not open the queue item. Try again.",
    ] });
  replace(file, '<Tooltip label="Previous item" shortcut={{ keys: ["ArrowLeft"] }}>',
    '<Tooltip label={t("Previous item")} shortcut={{ keys: ["ArrowLeft"] }}>');
  replace(file, '<ShortcutRow label="Previous item">', '<ShortcutRow label={t("Previous item")}>');
  replace(file, 'aria-label="Previous item"', 'aria-label={t("Previous item")}');
  replace(file, "              complete + next ·\n", "              {t(\"complete + next\")} ·\n",
    { allowSourceKeys: ["complete + next"] });
  replace(file, "              skip\n", "              {t(\"skip\")}\n");
  replace(file, 'aria-label="Show keyboard shortcuts"', 'aria-label={t("Show keyboard shortcuts")}');
  replace(file, "              shortcuts\n", "              {t(\"shortcuts\")}\n");
  replace(file, '              label="Skip to next item"\n              shortcut={{ keys: ["ArrowRight"] }}',
    '              label={t("Skip to next item")}\n              shortcut={{ keys: ["ArrowRight"] }}');
  replace(file, '<ShortcutRow label="Skip to next item">', '<ShortcutRow label={t("Skip to next item")}>');
  replace(file, 'aria-label="Skip to next item"', 'aria-label={t("Skip to next item")}');
  replace(file, '                    ? "Mark completed"\n                    : "Mark completed + go to next item"',
    '                    ? t("Mark completed")\n                    : t("Mark completed + go to next item")');
  replace(file, "<span>Mark Completed</span>", "<span>{t(\"Mark Completed\")}</span>");
  replace(file, "                Completed\n", "                {t(\"Completed\")}\n");
  replace(file, "              Keyboard shortcuts\n", "              {t(\"Keyboard shortcuts\")}\n");
  replace(file, "                Navigate\n", "                {t(\"Navigate\")}\n");
  replace(file, 'label="Complete & go to next item"', 'label={t("Complete & go to next item")}');
  replace(file, "                Score the item\n", "                {t(\"Score the item\")}\n");
  replace(file, 'label="Move between score fields"', 'label={t("Move between score fields")}');
  replace(file, 'label="Select an option on the focused field"',
    'label={t("Select an option on the focused field")}');
  replace(file, 'label="Edit a field / open a dropdown"', 'label={t("Edit a field / open a dropdown")}');
  replace(file, 'label="Commit a number / leave a text field"',
    'label={t("Commit a number / leave a text field")}');
  replace(file,
    '              Bare{" "}\n              <span className="hidden md:inline-flex">\n                <KeyboardShortcut size="sm" keys={["Enter"]} />\n              </span>{" "}\n              inside a text field (e.g. Feedback) inserts a new line — use{" "}\n              <span className="hidden md:inline-flex">\n                <KeyboardShortcut size="sm" keys={["Mod", "Enter"]} />\n              </span>{" "}\n              to complete.\n',
    '              {rich("Bare {enter} inside a text field (e.g. Feedback) inserts a new line — use {complete} to complete.", {\n                enter: (\n                  <span className="hidden md:inline-flex">\n                    <KeyboardShortcut size="sm" keys={["Enter"]} />\n                  </span>\n                ),\n                complete: (\n                  <span className="hidden md:inline-flex">\n                    <KeyboardShortcut size="sm" keys={["Mod", "Enter"]} />\n                  </span>\n                ),\n              })}\n',
    { allowSourceKeys: ["Bare {enter} inside a text field (e.g. Feedback) inserts a new line — use {complete} to complete."] });
}

function instrumentObjectNotFound({ localeHook, replace }) {
  const file = "features/annotation-queues/components/ObjectNotFoundCard.tsx";
  localeHook(file);
  replace(file,
    'export const ObjectNotFoundCard = ({\n  type,\n}: {\n  type: "TRACE" | "OBSERVATION" | "SESSION";\n}) => (\n  <Card className="flex h-full w-full items-center justify-center border-none p-6">\n    <div className="text-center">\n      <SearchXIcon size="xl" color="muted" __rawClassName="mx-auto mb-2" />\n      <p className="text-muted-foreground text-sm capitalize">\n        {type.toLowerCase()} not found. Likely deleted.\n      </p>\n    </div>\n  </Card>\n);',
    `export const ObjectNotFoundCard = ({\n  type,\n}: {\n  type: "TRACE" | "OBSERVATION" | "SESSION";\n}) => {\n  const { t, enumLabel } = useDesktopLocale("annotation");\n  return (\n    <Card className="flex h-full w-full items-center justify-center border-none p-6">\n      <div className="text-center">\n        <SearchXIcon size="xl" color="muted" __rawClassName="mx-auto mb-2" />\n        <p className="text-muted-foreground text-sm capitalize">\n          {t("{type} not found. Likely deleted.", {\n            type: enumLabel(type, {\n              TRACE: "trace",\n              OBSERVATION: "observation",\n              SESSION: "session",\n            }),\n          })}\n        </p>\n      </div>\n    </Card>\n  );\n};`,
    { allowSourceKeys: ["{type} not found. Likely deleted.", "trace", "observation", "session"] });
}

function instrumentTraceProcessor({ localeHook, replace }) {
  const file = "features/annotation-queues/components/processors/TraceAnnotationProcessor.tsx";
  addLocale(localeHook, replace, file, "  const { isV4 } = useReadPath();");
  replace(file, '<div className="p-3">Loading...</div>', '<div className="p-3">{t("Loading...")}</div>');
}

function instrumentSessionProcessor({ localeHook, replace }) {
  const file = "features/annotation-queues/components/processors/SessionAnnotationProcessor.tsx";
  addLocale(localeHook, replace, file, "  const [sessionDetailStore] = useState(() =>", "t, formatDate");
  replace(file, 'name: "Session ID"', 'name: t("Session ID")');
  replace(file, "<span>Add comment</span>", "<span>{t(\"Add comment\")}</span>");
  replace(file, 'text={`Env: ${data.environment}`}', 'text={t("Env: {environment}", { environment: data.environment })}',
    { allowSourceKeys: ["Env: {environment}"] });
  replace(file, 'text={`Total traces: ${totalTracesForBadge}`}',
    'text={t("Total traces: {count}", { count: totalTracesForBadge })}',
    { allowSourceKeys: ["Total traces: {count}"] });
  replace(file, 'text="Custom session view"', 'text={t("Custom session view")}');
  replace(file, "                Failed to load traces for this session.\n",
    "                {t(\"Failed to load traces for this session.\")}\n");
  replace(file, "                      Trace: {trace.name} ({trace.id})&nbsp;↗\n",
    "                      {t(\"Trace:\")} {trace.name} ({trace.id}){\"\\u00a0↗\"}\n");
  replace(file, "{trace.timestamp.toLocaleString()}",
    '{formatDate(trace.timestamp, { year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" })}');
  replace(file, 'text={`Load ${Math.min(traces.length - visibleTraces, PAGE_SIZE)} More`}',
    'text={t({\n                      key: "Load {count} More",\n                      one: "Load {count} More",\n                      other: "Load {count} More",\n                    }, { count: Math.min(traces.length - visibleTraces, PAGE_SIZE) })}',
    { allowSourceKeys: ["Load {count} More"] });
}

function instrumentOutputCorrections({ localeHook, replace }) {
  const file = "features/annotation-queues/components/processors/components/ConnectedSessionOutputCorrectionsDialog/ConnectedSessionOutputCorrectionsDialog.tsx";
  addLocale(localeHook, replace, file, "  const observations = api.sessions.observationsForTraceFromEvents.useQuery(", "t, rich, formatDate");
  replace(file, '<Dialog title="Output corrections" size="lg" noCapture>',
    '<Dialog title={t("Output corrections")} size="lg" noCapture>');
  replace(file, '{trace.name ?? "Trace"}', '{trace.name ?? t("Trace")}');
  replace(file,
    '          Corrections apply to a trace’s or observation’s entire output, not\n          individual conversation messages. Changes are saved automatically.\n',
    '          {t("Corrections apply to a trace’s or observation’s entire output, not individual conversation messages. Changes are saved automatically.")}\n',
    { allowSourceKeys: ["Corrections apply to a trace’s or observation’s entire output, not individual conversation messages. Changes are saved automatically."] });
  replace(file, "                Failed to load output corrections.\n",
    "                {t(\"Failed to load output corrections.\")}\n");
  replace(file,
    '                  No outputs available to correct here.{" "}\n                  <a\n                    className="underline"\n                    href={`/project/${projectId}/traces/${trace.id}`}\n                    target="_blank"\n                    rel="noopener noreferrer"\n                  >\n                    Open trace\n                  </a>{" "}\n                  to inspect its output and correction options.\n',
    '                  {rich("No outputs available to correct here. {link} to inspect its output and correction options.", {\n                    link: (\n                      <a\n                        className="underline"\n                        href={`/project/${projectId}/traces/${trace.id}`}\n                        target="_blank"\n                        rel="noopener noreferrer"\n                      >\n                        {t("Open trace")}\n                      </a>\n                    ),\n                  })}\n',
    { allowSourceKeys: ["No outputs available to correct here. {link} to inspect its output and correction options."] });
  replace(file, 'aria-label={`Output correction for ${observation.name ?? observation.id}`}',
    'aria-label={t("Output correction for {name}", { name: observation.name ?? observation.id })}',
    { allowSourceKeys: ["Output correction for {name}"] });
  replace(file, '{observation.name ?? "Observation"}', '{observation.name ?? t("Observation")}');
  replace(file, '{isTraceOutput ? "Open trace" : "Open observation"}',
    '{isTraceOutput ? t("Open trace") : t("Open observation")}');
  replace(file, "{observation.startTime.toLocaleString()}",
    '{formatDate(observation.startTime, { year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" })}');
  replace(file,
    '                        Original output preview only. Open the observation for\n                        its full output; the correction editor starts empty\n                        rather than copying a truncated output.\n',
    '                        {t("Original output preview only. Open the observation for its full output; the correction editor starts empty rather than copying a truncated output.")}\n',
    { allowSourceKeys: ["Original output preview only. Open the observation for its full output; the correction editor starts empty rather than copying a truncated output."] });
  replace(file,
    '                  Showing the first 50 observations.{" "}\n                  <a\n                    className="underline"\n                    href={`/project/${projectId}/traces/${trace.id}`}\n                    target="_blank"\n                    rel="noopener noreferrer"\n                  >\n                    Open trace\n                  </a>{" "}\n                  for the remaining observations.\n',
    '                  {rich("Showing the first 50 observations. {link} for the remaining observations.", {\n                    link: (\n                      <a\n                        className="underline"\n                        href={`/project/${projectId}/traces/${trace.id}`}\n                        target="_blank"\n                        rel="noopener noreferrer"\n                      >\n                        {t("Open trace")}\n                      </a>\n                    ),\n                  })}\n',
    { allowSourceKeys: ["Showing the first 50 observations. {link} for the remaining observations."] });
}

function instrumentDrawer({ localeHook, replace }) {
  const file = "features/annotation-queues/components/shared/AnnotationDrawerSection.tsx";
  addLocale(localeHook, replace, file, "  const session = useSession();");
  replace(file, "                Currently edited by {item.lockedByUser.name}\n",
    "                {t(\"Currently edited by {name}\", { name: item.lockedByUser.name })}\n",
    { allowSourceKeys: ["Currently edited by {name}"] });
  replace(file, 'aria-label="Other scores"', 'aria-label={t("Other scores")}');
  replace(file, "<h2 className=\"text-sm font-bold\">Other scores</h2>",
    "<h2 className=\"text-sm font-bold\">{t(\"Other scores\")}</h2>");
  replace(file, "            Eval, API, and annotation scores outside this queue. Read-only.\n",
    "            {t(\"Eval, API, and annotation scores outside this queue. Read-only.\")}\n");
  replace(file, 'label="Source"', 'label={t("Source")}');
}

function instrumentRunState({ replace }) {
  const file = "features/annotation-queues/state/annotationQueueRun.ts";
  replace(file,
    'function completeFailureMessage(error: AnnotationScoreSaveError): string {',
    'function completeFailureDetail(error: AnnotationScoreSaveError): string {');
  replace(file, '  return `Could not complete this item. ${sentence} Try again.`;\n}', '  return sentence;\n}');
  replace(file, '    error: { action: Transition; message: string } | null;',
    '    error: {\n      action: Transition;\n      code: "open" | "refresh" | "complete" | "score-save";\n      detail?: string;\n    } | null;');
  replace(file,
    '      let message = "Could not open the queue item. Try again.";\n      if (name === "complete" && completed)\n        message =\n          "Item completed, but the queue could not refresh. Try again to continue.";\n      else if (name === "complete" && error instanceof AnnotationScoreSaveError)\n        message = completeFailureMessage(error);\n      else if (name === "complete")\n        message = "Could not complete this item. Try again.";\n      store.setState({\n        error: {\n          action: name,\n          message,\n        },\n      });',
    '      const code =\n        name === "complete" && completed\n          ? "refresh"\n          : name === "complete" && error instanceof AnnotationScoreSaveError\n            ? "score-save"\n            : name === "complete"\n              ? "complete"\n              : "open";\n      store.setState({\n        error: {\n          action: name,\n          code,\n          detail:\n            code === "score-save" && error instanceof AnnotationScoreSaveError\n              ? completeFailureDetail(error)\n              : undefined,\n        },\n      });');
}
