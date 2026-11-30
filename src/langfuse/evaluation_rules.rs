use super::{
    evaluators::{self, INTERNAL_SOURCE},
    fail,
    tracing::{event_rows, event_wire, includes, observation, paginate, table_page},
};
use crate::{
    desktop::required,
    model::{Trace, now_ns, stable_id},
    resources::string_list,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const RULES: &str = "evaluation-rules";
const BACKFILLS: &str = "evaluation-backfills";
pub(super) const MAX_BACKFILL_ITEMS: u64 = 25_000;
const EXPERIMENT: &str = "experiment";
const EVENT: &str = "event";
const MAX_ASSIGNMENTS: usize = 100;

pub(super) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let operation = name.trim_start_matches("evalsV2.rules.");
    match operation {
        "list"
        | "filterOptions"
        | "reusableFilters"
        | "listForExperimentDataset"
        | "listRulesForEvaluator" => browse(store, project, operation, input),
        "get" => {
            let id = required(input, "ruleId")?;
            let rule = store
                .resource(project, RULES, id)?
                .filter(|rule| rule["id"] == id && visible(rule))
                .ok_or_else(|| fail("NOT_FOUND", "Rule not found"))?;
            wire(store, project, rule)
        }
        "suggestName" => Ok(Value::Null),
        "costByRuleIds" => evaluators::costs(store, project, &input["ruleIds"], "ruleId"),
        "create"
        | "createOrAttachFromEvaluatorFilters"
        | "update"
        | "setEnabled"
        | "attach"
        | "detach" => change(store, project, operation, input),
        "delete" | "deleteMany" | "setManyEnabled" => bulk(store, project, operation, input),
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn visible(rule: &Value) -> bool {
    rule["assignments"].is_array()
}

fn wire(store: &Store, project: &str, mut rule: Value) -> Result<Value> {
    let assignments = rule["assignments"]
        .as_array_mut()
        .context("Rule assignments are invalid")?;
    for assignment in assignments {
        let id = required(assignment, "evaluatorId")?;
        let evaluator = evaluators::get(store, project, id)?;
        assignment["evaluator"] = json!({"id":evaluator["id"],"name":evaluator["name"],
            "type":evaluator["type"],"description":evaluator["description"],"latestVersion":evaluator["latestVersion"],
            "blockedAt":evaluator["blockedAt"],"isBuiltIn":evaluator["isBuiltIn"]});
    }
    rule["creator"] = json!("Local");
    rule["createdByUser"] = json!({"id":"confuse-local","name":"Local","email":null});
    rule["upgradeRequired"] = json!(false);
    Ok(rule)
}

fn matching(rule: &Value, input: &Value) -> bool {
    let search = input["search"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    rule["name"]
        .as_str()
        .is_some_and(|name| name.to_lowercase().contains(&search))
        && input["targetObjects"]
            .as_array()
            .is_none_or(|kinds| kinds.contains(&rule["targetObject"]))
        && input["enabled"]
            .as_bool()
            .is_none_or(|enabled| rule["enabled"] == enabled)
        && includes(rule, &input["filter"])
}

fn experiment_scope(rule: &Value, dataset: &str) -> bool {
    rule["filter"].as_array().is_some_and(|filters| {
        let root = filters.iter().any(|filter| {
            filter["column"] == "isExperimentItemRootSpan" && filter["value"] == true
        });
        (rule["targetObject"] == EXPERIMENT || (rule["targetObject"] == EVENT && root))
            && filters.iter().any(|filter| {
                matches!(
                    filter["column"].as_str(),
                    Some("experimentDatasetId" | "Dataset" | "datasetId")
                ) && matches!(filter["operator"].as_str(), Some("any of" | "in"))
                    && filter["value"]
                        .as_array()
                        .is_some_and(|values| values.iter().any(|id| id == dataset))
            })
    })
}

fn browse(store: &Store, project: &str, operation: &str, input: &Value) -> Result<Value> {
    let mut rules = store
        .resources(project, RULES)?
        .into_iter()
        .filter(visible)
        .map(|rule| wire(store, project, rule))
        .collect::<Result<Vec<_>>>()?;
    match operation {
        "filterOptions" => {
            let names = rules
                .iter()
                .filter_map(|rule| rule["name"].as_str())
                .collect::<BTreeSet<_>>();
            Ok(
                json!({"name":names,"creator":if rules.is_empty(){vec![]}else{vec!["Local"]},"hasUpgradeRequired":false}),
            )
        }
        "listForExperimentDataset" => {
            let dataset = required(input, "datasetId")?;
            rules.retain(|rule| experiment_scope(rule, dataset));
            Ok(json!(rules))
        }
        "listRulesForEvaluator" => {
            let evaluator = required(input, "evaluatorId")?;
            evaluators::get(store, project, evaluator)?;
            let assignments = rules.iter().flat_map(|rule| {
                rule["assignments"].as_array().into_iter().flatten()
                    .filter(|assignment| assignment["evaluatorId"] == evaluator)
                    .map(|assignment| json!({"id":assignment["id"],
                        "variableMapping":assignment["variableMapping"],
                        "evaluationRule":{"id":rule["id"],"name":rule["name"],"enabled":rule["enabled"],
                            "targetObject":rule["targetObject"],"timeScope":rule["timeScope"],
                            "filter":rule["filter"],"sampling":rule["sampling"]}}))
            }).collect::<Vec<_>>();
            Ok(json!(assignments))
        }
        "reusableFilters" => reusable(rules),
        _ => {
            rules.retain(|row| matching(row, input));
            let total = rules.len();
            let mut page = table_page(input);
            if page["orderBy"]["column"] == "enabled" {
                page["orderBy"]["column"] = json!("status");
            }
            Ok(json!({"rules":paginate(rules,&page)?,"totalItems":total}))
        }
    }
}

fn reusable(rules: Vec<Value>) -> Result<Value> {
    let mut groups = BTreeMap::<String, (Value, BTreeSet<String>)>::new();
    for rule in rules {
        let filter = &rule["filter"];
        if filter.as_array().is_none_or(Vec::is_empty) {
            continue;
        }
        let (preset, evaluators) = groups.entry(filter.to_string()).or_insert_with(|| {
            (
                json!({"filter":filter,"latestRuleId":rule["id"],"updatedAt":rule["updatedAt"]}),
                BTreeSet::new(),
            )
        });
        if rule["updatedAt"].as_str() > preset["updatedAt"].as_str() {
            preset["latestRuleId"] = rule["id"].clone();
            preset["updatedAt"] = rule["updatedAt"].clone();
        }
        for assignment in rule["assignments"].as_array().into_iter().flatten() {
            evaluators.insert(required(assignment, "evaluatorId")?.to_owned());
        }
    }
    let mut presets = groups
        .into_values()
        .map(|(mut data, evaluators)| {
            data["evaluatorCount"] = json!(evaluators.len());
            data
        })
        .collect::<Vec<_>>();
    presets.sort_by(|left, right| {
        right["evaluatorCount"]
            .as_u64()
            .cmp(&left["evaluatorCount"].as_u64())
            .then_with(|| right["updatedAt"].as_str().cmp(&left["updatedAt"].as_str()))
    });
    presets.truncate(20);
    Ok(json!(presets))
}

fn read(tx: &Transaction<'_>, project: &str, id: &str) -> Result<Value> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT data FROM resources WHERE project=?1 AND kind=?2 AND id=?3",
            params![project, RULES, id],
            |row| row.get(0),
        )
        .optional()?;
    raw.as_deref()
        .map(decode::<Value>)
        .transpose()?
        .filter(visible)
        .ok_or_else(|| fail("NOT_FOUND", "Rule not found"))
}

fn change(store: &Store, project: &str, operation: &str, input: &Value) -> Result<Value> {
    let (rule, action) = store.transaction(|tx| {
        let existing = match operation {
            "create" => None,
            "createOrAttachFromEvaluatorFilters" => {
                let mut query = tx.prepare("SELECT data FROM resources WHERE project=?1 AND kind=?2 AND
                    json_extract(data,'$.enabled')=1 AND json_extract(data,'$.targetObject')=?3
                    AND json_extract(data,'$.sampling')=?4 ORDER BY created_ns DESC")?;
                let rows = query.query_map(params![project,RULES,input["targetObject"].as_str().unwrap_or(EVENT),input["sampling"].as_f64()],|row| row.get::<_,String>(0))?;
                let candidates = rows.map(|row| decode::<Value>(&row?)).collect::<Result<Vec<_>>>()?;
                candidates.into_iter().find(|rule| visible(rule) && rule["filter"] == input["filter"])
            }
            _ => Some(read(tx, project, required(input,"ruleId")?)?),
        };
        let action = if existing.is_some() { "attached" } else { "created" };
        let mut rule = existing.unwrap_or_else(|| json!({"name":input["name"],"filter":input["filter"],
            "targetObject":input["targetObject"].as_str().unwrap_or(EVENT),"sampling":input["sampling"],
            "enabled":false,"assignments":[],"createdByUserId":"confuse-local","timeScope":["NEW"]}));
        let was_enabled = rule["enabled"] == true;
        let mut enabled = input["enabled"].as_bool().unwrap_or(was_enabled);
        let mut assignments = rule["assignments"].as_array().cloned().context("Invalid evaluator assignments")?;
        match operation {
            "create" | "update" => {
                for field in ["name", "filter", "sampling"] {
                    if let Some(value) = input.get(field) {
                        rule[field] = value.clone();
                    }
                }
                let field = if operation == "create" { "evaluatorAssignments" } else { "evaluatorMappings" };
                if let Some(data) = input.get(field) {
                    assignments = data.as_array().cloned().context("Invalid evaluator assignments")?;
                }
            }
            "attach" | "createOrAttachFromEvaluatorFilters" => {
                let id = required(input,"evaluatorId")?;
                if !assignments.iter().any(|assignment| assignment["evaluatorId"] == id) {
                    assignments.push(json!({"evaluatorId":id,"variableMapping":input["variableMapping"]}));
                }
                enabled = enabled || input["enableRule"] == true || operation == "createOrAttachFromEvaluatorFilters";
                if rule["name"].is_null() {
                    rule["name"] = json!("Observation evaluation");
                }
            }
            "detach" => {
                let id = required(input,"evaluatorId")?;
                assignments.retain(|assignment| assignment["evaluatorId"] != id);
                enabled &= !assignments.is_empty();
            }
            "setEnabled" => {
                if let Some(sampling) = input.get("sampling") {
                    rule["sampling"] = sampling.clone();
                }
            }
            _ => unreachable!(),
        }
        let target = required(&rule,"targetObject")?;
        if !matches!(target, EVENT | EXPERIMENT) {
            bail!("Choose an observation or experiment rule");
        }
        let name = required(&rule,"name")?.trim();
        if name.is_empty() || name.chars().count() > 500 || rule["filter"].as_array().is_none_or(|filters| filters.len() > 100) {
            bail!("Invalid rule name or filter");
        }
        if rule["sampling"].as_f64().is_none_or(|rate| !(0.0..=1.0).contains(&rate)) {
            bail!("Invalid rule sampling rate");
        }
        if enabled && assignments.is_empty() {
            if input["enabled"] == true {
                bail!("Add an evaluator before enabling the rule");
            }
            enabled = false;
        }
        let assignments = validate_assignments(tx, project, &rule["assignments"], assignments)?;
        rule["name"] = json!(name);
        rule["assignments"] = json!(assignments);
        set_enabled(&mut rule, was_enabled, enabled);
        Ok((Store::write_resource(tx,project,RULES,rule)?, action))
    })?;
    let rule = wire(store, project, rule)?;
    Ok(if operation == "createOrAttachFromEvaluatorFilters" {
        json!({"action":action,"rule":rule})
    } else {
        rule
    })
}

fn validate_assignments(
    tx: &Transaction<'_>,
    project: &str,
    existing: &Value,
    assignments: Vec<Value>,
) -> Result<Vec<Value>> {
    if assignments.len() > MAX_ASSIGNMENTS {
        bail!("Too many evaluators assigned to a rule");
    }
    let mut seen = BTreeSet::new();
    assignments
        .into_iter()
        .map(|assignment| {
            let id = required(&assignment, "evaluatorId")?;
            if !seen.insert(id.to_owned()) {
                bail!("An evaluator may only be added once");
            }
            let found: Option<String> = tx
                .query_row(
                    "SELECT data FROM resources WHERE project=?1 AND kind='evaluators' AND id=?2",
                    params![project, id],
                    |row| row.get(0),
                )
                .optional()?;
            let evaluator: Value = decode(found.as_deref().context("Evaluator not found")?)?;
            let version = &evaluator["latestVersion"];
            if !version.is_object() {
                bail!("Evaluator version not found");
            }
            let override_mapping = &assignment["variableMapping"];
            let mapping = if override_mapping.is_null() {
                &version["variableMapping"]
            } else {
                override_mapping
            };
            if !mapping.is_null() && !mapping.is_array() {
                bail!("Invalid rule variable mapping");
            }
            for var in string_list(&version["vars"]) {
                if !mapping.as_array().is_some_and(|items| {
                    items.iter().any(|entry| {
                        entry["templateVariable"] == var
                            && matches!(
                                entry["selectedColumnId"].as_str(),
                                Some(
                                    "input"
                                        | "output"
                                        | "metadata"
                                        | "toolCalls"
                                        | "experimentItemExpectedOutput"
                                        | "experimentItemMetadata"
                                )
                            )
                    })
                }) {
                    bail!("Choose a field for variable {var}");
                }
            }
            let key = existing
                .as_array()
                .into_iter()
                .flatten()
                .find(|entry| entry["evaluatorId"] == id)
                .and_then(|entry| entry["id"].as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            Ok(json!({"id":key,"evaluatorId":id,"variableMapping":override_mapping}))
        })
        .collect()
}

fn set_enabled(rule: &mut Value, was_enabled: bool, enabled: bool) {
    rule["enabled"] = json!(enabled);
    rule["status"] = json!(if enabled { "ACTIVE" } else { "INACTIVE" });
    if enabled && !was_enabled {
        rule["scanFromNs"] = json!(now_ns());
        rule["scanFromId"] = json!("");
    }
}

fn bulk(store: &Store, project: &str, operation: &str, input: &Value) -> Result<Value> {
    let ids = if input["isBatchAction"] == true {
        store
            .resources(project, RULES)?
            .into_iter()
            .filter(visible)
            .map(|rule| wire(store, project, rule))
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .filter(|rule| matching(rule, input))
            .filter_map(|rule| rule["id"].as_str().map(str::to_owned))
            .collect()
    } else if let Some(id) = input["ruleId"].as_str() {
        vec![id.to_owned()]
    } else {
        let ids = string_list(&input["ruleIds"]);
        if ids.is_empty() || ids.len() > 100 {
            bail!("Choose up to 100 evaluation rules");
        }
        ids
    };
    store.transaction(|tx| {
        for id in ids.iter().collect::<BTreeSet<_>>() {
            let mut rule = read(tx, project, id)?;
            if operation != "setManyEnabled" {
                tx.execute(
                    "DELETE FROM resources WHERE project=?1 AND kind=?2 AND id=?3",
                    params![project, RULES, id],
                )?;
                continue;
            }
            let enabled = input["enabled"]
                .as_bool()
                .context("Rule enabled state is required")?;
            if enabled && rule["assignments"].as_array().is_none_or(Vec::is_empty) {
                bail!("Add an evaluator before enabling the rule");
            }
            let was_enabled = rule["enabled"] == true;
            set_enabled(&mut rule, was_enabled, enabled);
            Store::write_resource(tx, project, RULES, rule)?;
        }
        Ok(json!({"success":true,"count":ids.len()}))
    })
}

pub(crate) async fn worker(store: Store) {
    let mut timer = tokio::time::interval(std::time::Duration::from_secs(3));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        if let Ok(projects) = store.projects() {
            for project in projects {
                if let Ok(rules) = store.resources(&project.id, RULES) {
                    for rule in rules
                        .into_iter()
                        .filter(|rule| visible(rule) && rule["enabled"] == true)
                    {
                        let _ = poll(&store, &project.id, &rule, now_ns() - 10_000_000_000).await;
                    }
                }
                if let Ok(jobs) = store.resources(&project.id, BACKFILLS) {
                    for job in jobs.into_iter().filter(|job| job["status"] == "QUEUED") {
                        let _ = process_batch(&store, &project.id, &job).await;
                    }
                }
            }
        }
    }
}

async fn poll(store: &Store, project: &str, rule: &Value, until: i64) -> Result<()> {
    let since = rule["scanFromNs"]
        .as_i64()
        .context("Rule cursor is missing")?;
    let after = rule["scanFromId"].as_str().unwrap_or_default();
    let id = required(rule, "id")?;
    let ready = store.access(|conn| {
        let mut query = conn.prepare("SELECT data,received_ns FROM traces WHERE project=?1 AND
            (received_ns,id)>(?2,?3) AND received_ns<=?4 AND source<>?5 ORDER BY received_ns,id LIMIT 12")?;
        query.query_map(params![project,since,after,until,INTERNAL_SOURCE], |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?)))?
            .map(|row| {let (data,time)=row?; Ok((decode::<Trace>(&data)?,time))}).collect::<Result<Vec<_>>>()
    })?;
    for (trace, received) in ready {
        let target_is_experiment = trace.source == "Experiment";
        if rule["targetObject"] != EXPERIMENT || target_is_experiment {
            evaluate_trace(store, project, rule, &trace).await?;
        }
        let active = store.access(|conn| {
            Ok(conn.execute(
                "UPDATE resources SET data=json_set(data,
            '$.scanFromNs',?4,'$.scanFromId',?5) WHERE project=?1 AND kind=?2 AND id=?3
            AND json_extract(data,'$.enabled')=1 AND json_extract(data,'$.updatedAt')=?6",
                params![
                    project,
                    RULES,
                    id,
                    received,
                    trace.id,
                    rule["updatedAt"].as_str()
                ],
            )? == 1)
        })?;
        if !active {
            break;
        }
    }
    Ok(())
}

async fn evaluate_trace(store: &Store, project: &str, rule: &Value, trace: &Trace) -> Result<()> {
    let (observations, _) =
        store.observations(project, Some(&trace.id), None, i64::MAX as usize, 0)?;
    let experiment = if trace.source == "Experiment" {
        experiment_context(store, project, &trace.id)?
    } else {
        Value::Null
    };
    for observation in observations {
        let row = evaluation_sample(&observation, trace, project, &experiment);
        if !includes(&row, &rule["filter"])
            || (rule["targetObject"] == EXPERIMENT && row["isExperimentItemRootSpan"] != true)
        {
            continue;
        }
        evaluate_sample(store, project, rule, &row).await?;
    }
    Ok(())
}

pub(super) fn evaluation_sample(
    observation: &crate::model::Observation,
    trace: &Trace,
    project: &str,
    experiment: &Value,
) -> Value {
    let mut row = event_wire(observation, trace, project, true);
    row["toolCalls"] = observation.metadata["toolCalls"].clone();
    row["experimentDatasetId"] = experiment["datasetId"].clone();
    row["experimentId"] = experiment["experimentId"].clone();
    row["experimentName"] = experiment["experimentName"].clone();
    row["isExperimentItemRootSpan"] =
        json!(experiment.is_object() && observation.parent_id.is_none());
    row["experimentItemExpectedOutput"] = experiment["expectedOutput"].clone();
    row["experimentItemMetadata"] = experiment["metadata"].clone();
    row
}

async fn evaluate_sample(store: &Store, project: &str, job: &Value, sample: &Value) -> Result<()> {
    let id = required(job, "id")?;
    let trace_id = required(sample, "traceId")?;
    let observation_id = required(sample, "id")?;
    let target = stable_id(&[trace_id, observation_id], 16);
    let fraction = u32::from_str_radix(&stable_id(&[id, &target], 4), 16)? as f64 / 4_294_967_296.;
    if fraction >= job["sampling"].as_f64().unwrap_or_default() {
        return Ok(());
    }
    for assignment in job["assignments"].as_array().into_iter().flatten() {
        let evaluator_id = required(assignment, "evaluatorId")?;
        if evaluators::has_run(store, project, evaluator_id, id, &target)? {
            continue;
        }
        let Ok(evaluator) = evaluators::get(store, project, evaluator_id) else {
            continue;
        };
        let mapping = if assignment["variableMapping"].is_null() {
            &evaluator["definition"]["variableMapping"]
        } else {
            &assignment["variableMapping"]
        };
        let mut result = evaluators::evaluate(
            store,
            project,
            Some(evaluator_id),
            &evaluator["definition"],
            sample,
            mapping,
        )
        .await
        .unwrap_or_else(|error| json!({"success":false,"error":error.to_string()}));
        result["targetTraceId"] = json!(trace_id);
        result["evaluatorVersionId"] = evaluator["latestVersion"]["id"].clone();
        if result["success"] == true {
            for mut score in evaluation_scores(&evaluator, &result) {
                let mut metadata = score["metadata"].as_object().cloned().unwrap_or_default();
                metadata.insert("evaluatorId".into(), json!(evaluator_id));
                metadata.insert("evaluationRuleId".into(), json!(id));
                metadata.insert(
                    "executionTraceId".into(),
                    result["executionTraceId"].clone(),
                );
                let label = if evaluator["type"] == "CODE" {
                    format!("{}:{}", score["name"], score["value"])
                } else {
                    score["value"].to_string()
                };
                score["id"] = json!(stable_id(&[id, evaluator_id, &target, &label], 16));
                score["traceId"] = json!(trace_id);
                score["observationId"] = json!(observation_id);
                score["source"] = json!("EVAL");
                score["evaluatorId"] = json!(evaluator_id);
                score["metadata"] = json!(metadata);
                if let Some(config) = score["configId"].as_str()
                    && store.resource(project, "score-configs", config)?.is_none()
                {
                    score["configId"] = Value::Null;
                }
                store.put_score(project, score)?;
            }
        }
        evaluators::record_run(store, project, evaluator_id, id, &target, &result)?;
    }
    Ok(())
}

fn evaluation_scores(evaluator: &Value, result: &Value) -> Vec<Value> {
    if let Some(scores) = result["scores"].as_array() {
        return scores.clone();
    }
    let score = &result["result"]["score"];
    let values = score
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(score));
    values
        .iter()
        .map(|value| {
            json!({"name":evaluator["name"],
                "dataType":evaluator["definition"]["outputDefinition"]["dataType"],
                "value":value,"comment":result["result"]["reasoning"],
            })
        })
        .collect()
}

pub(super) fn queue_batch(store: &Store, project: &str, input: &Value) -> Result<Value> {
    if input["evalVersion"] != "v2"
        || input["sourceTable"]
            .as_str()
            .is_some_and(|source| source != "events")
    {
        bail!("Choose an observation evaluator and select observations");
    }
    let sampling = input["sampling"].as_f64().unwrap_or(1.0);
    let limit = input["rowLimit"].as_u64().unwrap_or(MAX_BACKFILL_ITEMS);
    let ids = string_list(&input["evaluatorIds"]);
    if !(0.0..=1.0).contains(&sampling)
        || !(1..=MAX_BACKFILL_ITEMS).contains(&limit)
        || ids.is_empty()
        || ids.len() > MAX_ASSIGNMENTS
    {
        bail!("Invalid evaluation selection");
    }
    let offsets = &input["evaluatorMappings"];
    let selection = ids
        .into_iter()
        .map(|id| {
            let mapping = offsets
                .as_array()
                .into_iter()
                .flatten()
                .find(|entry| entry["evaluatorId"] == id)
                .map(|entry| &entry["variableMapping"]);
            json!({"evaluatorId":id,"variableMapping":mapping})
        })
        .collect();
    let query = &input["query"];
    let targets = event_rows(store, project, query)?
        .into_iter()
        .filter(|row| row["source"] != INTERNAL_SOURCE)
        .take(limit as usize)
        .map(|row| json!({"traceId":row["traceId"],"id":row["id"]}))
        .collect::<Vec<_>>();
    store.transaction(|tx| {
        let assignments = validate_assignments(tx, project, &Value::Null, selection)?;
        let row = Store::write_resource(
            tx,
            project,
            BACKFILLS,
            json!({"status":"QUEUED",
            "assignments":assignments,"targets":targets,"sampling":sampling,"processed":0}),
        )?;
        Ok(json!({"id":row["id"]}))
    })
}

async fn process_batch(store: &Store, project: &str, job: &Value) -> Result<()> {
    let id = required(job, "id")?;
    let cursor = job["processed"].as_u64().unwrap_or(0) as usize;
    let targets = job["targets"]
        .as_array()
        .context("Batch targets are missing")?;
    let mut processed = cursor;
    for reference in targets.iter().skip(cursor).take(12) {
        let trace_id = required(reference, "traceId")?;
        let observation_id = required(reference, "id")?;
        if let (Some(trace), Some(observation)) = (
            store.trace(project, trace_id)?,
            observation(store, project, trace_id, observation_id)?,
        ) {
            let context = experiment_context(store, project, trace_id)?;
            let row = evaluation_sample(&observation, &trace, project, &context);
            evaluate_sample(store, project, job, &row).await?;
        }
        processed += 1;
    }
    store.put_resource(
        project,
        BACKFILLS,
        json!({"id":id,"processed":processed,
        "status":if processed >= targets.len() {"COMPLETED"} else {"QUEUED"},
        "finishedAt":(processed >= targets.len()).then(|| crate::model::iso(now_ns()))}),
    )?;
    Ok(())
}

pub(super) fn experiment_context(store: &Store, project: &str, trace: &str) -> Result<Value> {
    let entry: Option<String> = store.access(|conn| Ok(conn.query_row(
        "SELECT data FROM resources WHERE project=?1 AND kind='experiment-items' AND json_extract(data,'$.traceId')=?2",
        params![project,trace],|row|row.get(0)).optional()?))?;
    let Some(entry) = entry else {
        return Ok(Value::Null);
    };
    let item: Value = decode(&entry)?;
    let experiment = store
        .resource(project, "experiments", required(&item, "experimentId")?)?
        .unwrap_or_default();
    let dataset_item = store
        .resource(project, "dataset-items", required(&item, "datasetItemId")?)?
        .unwrap_or_default();
    Ok(
        json!({"datasetId":experiment["datasetId"],"experimentId":experiment["id"],"experimentName":experiment["metadata"]["experiment_name"],
        "expectedOutput":item["expectedOutput"],"metadata":item.get("datasetItemMetadata").unwrap_or(&dataset_item["metadata"])}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        langfuse,
        model::{Observation, Record},
        store::DEFAULT_PROJECT,
    };
    use axum::{Json, Router, routing::post};

    #[tokio::test]
    async fn upstream_judge_versions_and_live_scores_are_project_scoped_and_retry_safe() {
        let store = Store::memory().unwrap();
        let project = DEFAULT_PROJECT;
        let other = store.create_project("Other").unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let app = Router::new().route("/v1/chat/completions", post(|Json(body): Json<Value>| async move {
                assert_eq!(body["messages"][0]["role"], "system");
                assert_eq!(body["messages"][1]["content"], "Judge fixture");
                Json(json!({"choices":[{"message":{"content":"{\"score\":0.75,\"scoreExplanation\":\"Matched\"}"}}]}))
            }));
            axum::serve(listener, app).await.unwrap();
        });
        store
            .configure_provider(
                project,
                json!({"name":"fixture","format":"openai",
            "baseUrl":endpoint,"model":"fixture"}),
            )
            .unwrap();
        let mut input = json!({"projectId":project,"evaluatorId":Uuid::new_v4().to_string(),
            "name":"Quality","definition":{"type":"LLM_AS_JUDGE",
                "modelConfig":{"provider":"fixture","model":"fixture"},
                "promptMessages":[{"role":"system","content":"Score the answer."},{"role":"user","content":"Judge {{output}}"}],
                "variableMapping":[{"templateVariable":"output","selectedColumnId":"output","jsonSelector":"$.text"}],
                "outputDefinition":{"dataType":"NUMERIC","reasoning":{"description":""},"score":{"minValue":0,"maxValue":1}}}});
        let rpc = |procedure, input: Value| {
            let db = &store;
            async move {
                langfuse::request(db, &json!({"procedure":procedure,"input":input}))
                    .await
                    .unwrap()
            }
        };
        let first = rpc("evalsV2.create", input.clone()).await;
        let evaluator = first["data"]["id"].as_str().unwrap();
        let retried = rpc("evalsV2.create", input.clone()).await;
        assert_eq!(retried["data"]["versions"][0]["version"], 1);
        input["definition"]["promptMessages"][0]["content"] = json!("Score the answer carefully.");
        let amended = rpc("evalsV2.update", input.clone()).await;
        assert_eq!(amended["data"]["versions"][0]["version"], 2);
        let page = rpc(
            "evalsV2.versions",
            json!({"projectId":project,"evaluatorId":evaluator,"limit":1}),
        )
        .await;
        let older = rpc("evalsV2.versions",json!({"projectId":project,"evaluatorId":evaluator,"cursor":page["data"]["nextCursor"]})).await;
        assert_eq!(older["data"]["data"][0]["version"], 1);
        let hidden = rpc(
            "evalsV2.get",
            json!({"projectId":other.id,"evaluatorId":evaluator}),
        )
        .await;
        assert_eq!(hidden["error"]["code"], "NOT_FOUND");
        let rule = rpc("evalsV2.rules.create",json!({"projectId":project,"name":"Fixture rule","targetObject":"event",
            "enabled":true,"filter":[{"column":"name","type":"string","operator":"=","value":"fixture match"}],
            "sampling":1,"evaluatorAssignments":[{"evaluatorId":evaluator,"variableMapping":null}]})).await;
        let rule = &rule["data"];
        assert_eq!(rule["enabled"], true);
        let now = now_ns();
        store
            .ingest(
                project,
                &[Record {
                    trace: Trace {
                        id: "fixture-trace".into(),
                        name: "QA fixture".into(),
                        source: "SDK".into(),
                        received_ns: now,
                        start_ns: now,
                        ..Trace::default()
                    },
                    observation: Some(Observation {
                        id: "fixture-span".into(),
                        trace_id: "fixture-trace".into(),
                        kind: "GENERATION".into(),
                        name: "fixture match".into(),
                        start_ns: now,
                        output: json!({"text":"fixture"}),
                        ..Observation::default()
                    }),
                    root: true,
                }],
            )
            .unwrap();
        poll(&store, project, rule, now + 1).await.unwrap();
        poll(&store, project, rule, now + 1).await.unwrap();
        let (scores, count) = store
            .scores(project, Some("fixture-trace"), None, 10, 0)
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(scores[0]["value"], 0.75);
        assert_eq!(scores[0]["observationId"], "fixture-span");
        assert_eq!(store.scores(&other.id, None, None, 10, 0).unwrap().1, 0);
        let summary = rpc(
            "evalsV2.executionSummaries",
            json!({"projectId":project,"evaluatorIds":[evaluator]}),
        )
        .await;
        assert_eq!(summary["data"][evaluator], json!({"total":1,"failed":0}));
        server.abort();
    }
}
