// Keep Confuse's additional method in the pinned evaluator UI. As in build.mjs,
// every source boundary must match once, or staging stops before packaging.
import path from "node:path";

export function adaptEvaluatorPlugins(root, { replace, read, write }) {
  const edit = (name, before, after) => replace(path.join(root, name), before, after);
  const prepend = (name, code) => {
    const file = path.join(root, name);
    write(file, code + "\n" + read(file));
  };
  const locale = (name) => prepend(name, 'import { useDesktopLocale } from "@/src/confuse/DesktopLocale";');
  const definitionImport = 'import { pluginDefinition } from "@/src/confuse/plugins/definition";';
  const setup = "pages/EvaluatorSetupPage.tsx";
  const evaluators = "components/Evaluators/";
  const versions = evaluators + "EvaluatorVersionHistorySheet/components/";
  const definition = evaluators + "EvaluatorSetupEditor/components/DefinitionStep/";
  const toggle = evaluators + "EvaluationTypeConfiguration/components/EvaluationTypeToggle/EvaluationTypeToggle.tsx";
  const start = "components/EvaluatorGalleryView/components/EvaluatorGalleryStartRow/EvaluatorGalleryStartRow.tsx";
  const store = "store/evaluatorSetupStore/evaluatorSetupStore.ts";
  const history = versions + "EvaluatorVersionHistoryList/EvaluatorVersionHistoryList.tsx";
  const view = versions + "EvaluatorDefinitionView/EvaluatorDefinitionView.tsx";
  const detail = "pages/EvaluatorDetailPage.tsx";
  const clone = "fns/templateGallery/evaluatorToEvaluatorSetupDraft.ts";
  const panel = "components/EvaluatorTestPanel/components/TestSection/components/TestSectionContainer/TestSectionContainer.tsx";

  // Both the project overview and the definition editor have a management entry.
  prepend("pages/EvaluatorsPage.tsx", 'import { PluginManager } from "@/src/confuse/plugins/PluginManager";');
  edit("pages/EvaluatorsPage.tsx", "              <div className=\"flex gap-2\">\n                {showOnboarding",
    "              <div className=\"flex gap-2\">\n                <PluginManager project={projectId} />\n                {showOnboarding");
  edit("pages/NewEvaluatorPage.tsx", "  if (value === EvalTemplateTypeEnum.CODE)",
    '  if (value === "PLUGIN") return value;\n  if (value === EvalTemplateTypeEnum.CODE)');
  edit("pages/NewEvaluatorPage.tsx", "key={templateKey ?? evaluatorId ?? initialType}",
    'key={JSON.stringify([projectId, templateKey, evaluatorId, initialType])}');
  const presentation = "fns/templateGallery/evaluatorMethodPresentation.ts";
  prepend(presentation, 'import { Blocks } from "@langfuse/icons";');
  edit(presentation, "  [EvalTemplateTypeEnum.CODE]: {", `  PLUGIN: {
    Icon: Blocks, label: "Plugin", tileClassName: "bg-muted text-foreground",
  },
  [EvalTemplateTypeEnum.CODE]: {`);
  edit("fns/evaluators/evaluatorTypeLabel.ts", "  switch (type) {", '  switch (type) {\n    case "PLUGIN": return "Plugin";');
  edit("constants/tableFilterColumns.ts", '  { value: EvalTemplateType.CODE, displayValue: "Code" },',
    '  { value: EvalTemplateType.CODE, displayValue: "Code" },\n  { value: "PLUGIN", displayValue: "Plugin" },');
  const badge = evaluators + "EvaluatorTypeBadge/EvaluatorTypeBadge.tsx";
  locale(badge);
  edit(badge, '  return <Badge color="filled" text={evaluatorTypeLabel(type)} />;',
    '  const { t } = useDesktopLocale();\n  return <Badge color="filled" text={type === "PLUGIN" ? t("Plugin") : evaluatorTypeLabel(type)} />;');
  const galleryBadge = "components/EvaluatorGalleryMethodBadge/EvaluatorGalleryMethodBadge.tsx";
  locale(galleryBadge);
  edit(galleryBadge, "  const { Icon, label }", "  const { t } = useDesktopLocale();\n  const { Icon, label }");
  edit(galleryBadge, "      {label}", '      {type === "PLUGIN" ? t("Plugin") : label}');
  locale(start);
  edit(start, "const EVALUATOR_START_OPTIONS = [", `const EVALUATOR_START_OPTIONS = [
  {
    type: "PLUGIN",
    title: "Plugin",
    description: "Use an installed evaluator.",
  },`);
  edit(start, "@2xl:grid-cols-3", "@lg:grid-cols-2 @4xl:grid-cols-4");
  edit(start, "  const handleCreate =", "  const { t } = useDesktopLocale();\n  const handleCreate =");
  edit(start, "{option.title}", '{option.type === "PLUGIN" ? t("Plugin") : option.title}');
  edit(start, "  const { t } = useDesktopLocale();", `  const { t } = useDesktopLocale();
  const description = option.type === "PLUGIN" ? t("Use an installed evaluator.") : option.description;`);
  edit(start, "title={option.description}\n        >\n          {option.description}", "title={description}\n        >\n          {description}");
  locale(toggle);
  edit(toggle, "  const selectedType =", `  const { t } = useDesktopLocale();
  const methods = [...evaluationTypes, { value: "PLUGIN", label: t("Plugin"), icon: getEvaluatorMethodIcon("PLUGIN") }];
  const selectedType =`);
  edit(toggle, "evaluationTypes.find(", "methods.find(");
  edit(toggle, "evaluationTypes.filter((type) => type.value === value)\n    : evaluationTypes;",
    "methods.filter((type) => type.value === value)\n    : methods;");
  // The editor shares a resizable pane with the test panel. Collapse methods by pane width.
  const configuration = evaluators + "EvaluationTypeConfiguration/EvaluationTypeConfiguration.tsx";
  edit(configuration, 'className="flex flex-wrap items-center gap-2 text-sm"', 'className="@container flex flex-wrap items-center gap-2 text-sm"');
  edit(configuration, '      <span>{mode === "CODE" ? "written in" : "with"}</span>',
    '      {mode !== "PLUGIN" && <span>{mode === "CODE" ? "written in" : "with"}</span>}');
  edit(toggle, 'min-w-52 flex-1 md:hidden', 'min-w-0 flex-1 @2xl:hidden');
  edit(toggle, 'hidden md:block', 'hidden @2xl:block');

  // No executable code or model credentials travel in a saved definition.
  prepend(store, 'import { pluginDefinition, type PluginDefinition } from "@/src/confuse/plugins/definition";');
  edit(store, "export type EvaluatorSetupStoreState = {", `export type EvaluatorSetupStoreState = {
  pluginDraft?: PluginDefinition;
  pluginModel?: string;
  pluginTestAccess?: string;
  pluginReady: boolean;`);
  edit(store, "    sourceCode: initialSourceCode,", `    pluginDraft: initialDefinition?.type === "PLUGIN" ? pluginDefinition(initialDefinition) : undefined,
    pluginModel: initialDefinition?.type === "PLUGIN" ? initialDefinition.model ?? undefined : undefined,
    pluginReady: false,
    sourceCode: initialSourceCode,`);
  edit(store, "          if (definition.type === EvalTemplateTypeEnum.CODE) {", `          if (definition.type === "PLUGIN") {
            return { type: definition.type, pluginDraft: definition, pluginReady: false, activeMapping: null };
          }
          if (definition.type === EvalTemplateTypeEnum.CODE) {`);
  const prepare = "fns/evaluators/prepareEvaluatorDraft.ts";
  edit(prepare, '  | "initialDefinition"', '  | "pluginDraft"\n  | "initialDefinition"');
  edit(prepare, "  const outputDefinition =", `  if (params.type === "PLUGIN") {
    return { definition: params.pluginDraft ?? null, mappings: [] };
  }
  const outputDefinition =`);
  const container = definition + "components/DefinitionStepContainer/DefinitionStepContainer.tsx";
  prepend(container, 'import { PluginEditor } from "@/src/confuse/plugins/PluginEditor";');
  edit(container, '    case "CODE":', `    case "PLUGIN":
      return <PluginEditor project={projectId} store={store}>
        {(editor) => <DefinitionStep {...stepProps} type="PLUGIN" typeConfiguration={null} codeEditor={editor} />}
      </PluginEditor>;
    case "CODE":`);
  edit(definition + "DefinitionStep.tsx", '      type: "CODE";', '      type: "CODE" | "PLUGIN";');
  edit(definition + "DefinitionStep.tsx", '    case "CODE":', '    case "PLUGIN":\n    case "CODE":');
  const footer = evaluators + "EvaluatorSetupFooter/EvaluatorSetupFooter.tsx";
  // A changed grant can require a new version without a config edit. The model is
  // tracked in both local dirty checks, never submitted in the plugin definition.
  for (const name of [setup, footer]) {
    edit(name, "definition: prepareEvaluatorDraft(state).definition,",
      'definition: prepareEvaluatorDraft(state).definition, pluginModel: state.type === "PLUGIN" ? state.pluginModel : undefined,');
  }
  edit(footer, "canSubmit: Boolean(definition) && hasCompleteMappings,",
    'canSubmit: Boolean(definition) && hasCompleteMappings && (state.type !== "PLUGIN" || state.pluginReady),');
  edit("hooks/useEvaluatorTestAvailability.ts", "  const definitionAvailable = useStore(store, (state) =>",
    '  const definitionAvailable = useStore(store, (state) =>\n    (state.type !== "PLUGIN" || state.pluginReady) &&');
  for (const name of [detail, clone, setup, history]) prepend(name, definitionImport);
  edit(detail, "  switch (type) {", '  switch (type) {\n    case "PLUGIN": return { ...pluginDefinition(latest), model: latest.model ?? undefined };');
  edit(clone, "  const definition =", `  if (evaluator.type === "PLUGIN") {
    return { name: evaluator.name, description: evaluator.description, definition: pluginDefinition(latest) };
  }
  const definition =`);
  edit(setup, '  if (version.type === "CODE") {', '  if (version.type === "PLUGIN") return pluginDefinition(version);\n  if (version.type === "CODE") {');
  edit(setup, "    sourceCode: version.sourceCode,", `    ...(initialEvaluator?.type === "PLUGIN" ? pluginDefinition(version) : {}),
    sourceCode: version.sourceCode,`);
  edit(setup, '    modelDraft.type === "CODE"', '    modelDraft.type === "CODE" || modelDraft.type === "PLUGIN"');
  edit(setup, '  const nameAIAssistanceAvailable =', '  const hasCloudSuggestions =');
  edit(setup, '  const effectiveDraftModel =',
    '  const nameAIAssistanceAvailable = hasCloudSuggestions && modelDraft.type !== "PLUGIN";\n  const effectiveDraftModel =');
  // Invalidate by request identity on every transition, including A → B → A.
  // A mutation can still settle after reset, for both successes and failures.
  edit(setup, '  const testEvaluator = api.evalsV2.test.useMutation({\n    onSuccess: (result) => {',
    `  const activeTest = useRef<object | null>(null);
  const testEvaluator = api.evalsV2.test.useMutation({
    onSuccess: (result, input) => {
      if (activeTest.current !== input) return;`);
  edit(setup, '    onError: (error) => {\n      setTestResult({ requestError: error.message });',
    `    onError: (error, input) => {
      if (activeTest.current !== input) return;
      setTestResult({ requestError: error.message });`);
  edit(setup, '    testEvaluator.mutate({', '    const request = {');
  edit(setup, '      startTime: selectedObservation.startTime,\n    });',
    `      startTime: selectedObservation.startTime,
    };
    activeTest.current = request;
    testEvaluator.mutate(request);`);
  edit(setup, '  const resetTestState = () => {', `  const resetTestState = () => {
    activeTest.current = null;
    testEvaluator.reset();`);
  edit(setup, '  const openSampleTrace = (observation: SampleObservation) => {',
    `  useEffect(() => {
    const unsubscribe = evaluatorSetupStore.subscribe((next, prev) => {
      if (next.type !== prev.type || (next.type === "PLUGIN" && (
        next.pluginDraft !== prev.pluginDraft || next.pluginTestAccess !== prev.pluginTestAccess
      ))) resetTestState();
    });
    return () => { activeTest.current = null; unsubscribe(); };
  }, [evaluatorSetupStore, testEvaluator.reset]);

  const openSampleTrace = (observation: SampleObservation) => {`);
  edit(setup, '      if (!definition) return;', '      if (!definition || (state.type === "PLUGIN" && !state.pluginReady)) return;');
  edit(setup, '    saveInFlightRef.current = true;', '    const savedTest = activeTest.current;\n    saveInFlightRef.current = true;');
  edit(setup, '          hasCompletedTestCall,\n          testRunCostUsd: lastTestRunCostUsd,',
    `          hasCompletedTestCall: savedTest === activeTest.current && hasCompletedTestCall,
          testRunCostUsd: savedTest === activeTest.current ? lastTestRunCostUsd : null,`);
  edit(setup, '    if (!definition || !selectedObservation?.traceId) return;', `    if (state.type === "PLUGIN" && !state.pluginReady) return;
    if (!definition || !selectedObservation?.traceId) return;`);
  edit(setup, '            definition.type === "CODE"\n', '            definition.type === "PLUGIN" || definition.type === "CODE"\n');
  edit(setup, '        await utils.evalsV2.filterOptions.invalidate({ projectId });', `        if (definition.type === "PLUGIN") await utils.evalsV2.invalidate();
        await utils.evalsV2.filterOptions.invalidate({ projectId });`);
  edit(setup, '          type: state.type,\n          defaultVariableMapping,', `          type: state.type,
          usesModel: evaluator.usesModel,
          defaultVariableMapping,`);
  edit(setup, '        evaluator: { id: string },', '        evaluator: { id: string; usesModel?: boolean },');
  edit(setup, '    type: EvalTemplateType;\n    defaultVariableMapping:', '    type: EvalTemplateType;\n    usesModel?: boolean;\n    defaultVariableMapping:');
  edit(setup, '              {initialEvaluator?.blockedAt && !draftResolvesEvaluatorBlock ? (',
    '              {initialEvaluator?.blockedAt && initialEvaluator.blockReason !== "PLUGIN_UNAVAILABLE" && !draftResolvesEvaluatorBlock ? (');
  edit(evaluators + "EvaluatorStatusBadge/EvaluatorStatusBadge.tsx", "        (blockReason\n",
    '        (blockReason && blockReason !== "PLUGIN_UNAVAILABLE"\n');
  edit(history, "  if (version.type === EvalTemplateTypeEnum.CODE) {",
    '  if (version.type === "PLUGIN") return pluginDefinition(version);\n  if (version.type === EvalTemplateTypeEnum.CODE) {');
  prepend(view, 'import { PluginSnapshot } from "@/src/confuse/plugins/PluginEditor";');
  edit(view, '  switch (definition.type) {', '  switch (definition.type) {\n    case "PLUGIN": return <PluginSnapshot definition={definition} />;');
  locale(panel);
  edit(panel, "  const type = useStore", "  const { t } = useDesktopLocale();\n  const type = useStore");
  edit(panel, "title={RESULT_TITLES[type]}", 'title={type === "PLUGIN" ? t("Plugin output") : RESULT_TITLES[type]}');
  edit("fns/evaluatorTesting/toTestResultPanelState.ts", 'if (params.type === "CODE")', 'if (params.type === "CODE" || params.type === "PLUGIN")');
  edit("fns/evaluators/evaluatorScoresUrl.ts", "    evaluatorType === EvalTemplateTypeEnum.CODE",
    '    evaluatorType === "PLUGIN" ? "confuse-plugin-eval" : evaluatorType === EvalTemplateTypeEnum.CODE');
  edit("fns/rules/ruleExecutionsUrl.ts", "        LangfuseInternalTraceEnvironment.LLMJudge,",
    '        LangfuseInternalTraceEnvironment.LLMJudge,\n        "confuse-plugin-eval",');

  edit("constants/experimentAndEvalFilters.ts", "  ...Object.values(LangfuseInternalTraceEnvironment),",
    '  ...Object.values(LangfuseInternalTraceEnvironment),\n  "confuse-plugin-eval",');

  // Observation/experiment plugins have direct sample access and no prompt mapping.
  edit("fns/variableMapping/prepareModernRuleVariableMapping.ts", "  if (evaluatorType === EvalTemplateTypeEnum.CODE) {",
    `  if (evaluatorType === "PLUGIN") return { defaultVariableMapping: [], initialVariableMapping: null };
  if (evaluatorType === EvalTemplateTypeEnum.CODE) {`);
  for (const name of ["fns/rules/prepareRuleCloneDraft.ts", "components/Rules/EditRuleDialog/components/EditRuleDialogContent/EditRuleDialogContent.tsx"]) {
    edit(name, "assignment.evaluator.type === EvalTemplateType.CODE ||",
      'assignment.evaluator.type === "PLUGIN" || assignment.evaluator.type === EvalTemplateType.CODE ||');
  }
  edit("components/Rules/EvaluatorMappingRow/EvaluatorMappingRow.tsx", "{!isCodeEvaluator ? (",
    '{!isCodeEvaluator && evaluatorType !== "PLUGIN" ? (');
  edit("components/Rules/EvaluatorRuleRelationships/EvaluatorRuleRelationships.tsx",
    "evaluatorType === EvalTemplateType.LLM_AS_JUDGE",
    '(evaluatorType === "PLUGIN" || evaluatorType === EvalTemplateType.LLM_AS_JUDGE)');
  const estimate = "hooks/useRuleCostEstimate.ts";
  edit(estimate, "        evaluatorType === EvalTemplateType.LLM_AS_JUDGE &&",
    '        (evaluatorType === "PLUGIN" || evaluatorType === EvalTemplateType.LLM_AS_JUDGE) &&');
  edit(estimate, "              assignment.evaluatorType === EvalTemplateType.LLM_AS_JUDGE,",
    '              (assignment.evaluatorType === "PLUGIN" || assignment.evaluatorType === EvalTemplateType.LLM_AS_JUDGE),');
  edit(estimate, "                evaluatorType: EvalTemplateType.LLM_AS_JUDGE,",
    '                evaluatorType: assignments.find((item) => item.evaluatorId === result.evaluatorId)?.evaluatorType ?? EvalTemplateType.LLM_AS_JUDGE,');
  edit(estimate, "shouldRunMissingTest: unprobedEvaluatorIds.length > 0,",
    'shouldRunMissingTest: unprobedEvaluatorIds.some((id) => assignments.some((item) => item.evaluatorId === id && item.evaluatorType === EvalTemplateType.LLM_AS_JUDGE)),');
  const saved = evaluators + "EvaluatorSavedDialogContainer/EvaluatorSavedDialogContainer.tsx";
  edit(saved, '  type: EvalTemplateType;\n  defaultVariableMapping:', '  type: EvalTemplateType;\n  usesModel?: boolean;\n  defaultVariableMapping:');
  edit(saved, "    if (hasRequestedMissingCostTest.current) return false;",
    '    if (evaluator.type === "PLUGIN" || hasRequestedMissingCostTest.current) return false;');
  edit(saved, "      evaluatorType={evaluator.type}",
    '      evaluatorType={evaluator.type === "PLUGIN" && !evaluator.usesModel ? EvalTemplateType.CODE : evaluator.type}');
  edit(saved, "  ) : evaluator.type !== EvalTemplateType.CODE && !isTraceTranscript ? (",
    '  ) : evaluator.type !== EvalTemplateType.CODE && (evaluator.type !== "PLUGIN" || evaluator.usesModel) && !isTraceTranscript ? (');
}
