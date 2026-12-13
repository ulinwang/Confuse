use super::{INTERNAL_SOURCE, catalog, registry};
use crate::{
    model::now_ns,
    observability::projections::event_rows,
    resources::string_list,
    shared::query::{includes, paginate, table_page},
    shared::{fail, required},
    store::{Store, decode},
};
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub(super) const RULES: &str = "evaluation-rules";
pub(super) const BACKFILLS: &str = "evaluation-backfills";
pub(crate) const MAX_BACKFILL_ITEMS: u64 = 25_000;
pub(super) const EXPERIMENT: &str = "experiment";
const EVENT: &str = "event";
const MAX_ASSIGNMENTS: usize = 100;

#[derive(Clone, Copy)]
pub(super) enum Job<'a> {
    Live(&'a Value),
    Backfill(&'a Value),
}

impl<'a> Job<'a> {
    pub(super) fn row(self) -> &'a Value {
        match self {
            Self::Live(row) | Self::Backfill(row) => row,
        }
    }

    pub(super) fn ensure_current(self, db: &Connection, project: &str) -> Result<()> {
        let Self::Live(rule) = self else {
            return Ok(());
        };
        let current: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind=?2 AND id=?3
             AND json_extract(data,'$.enabled')=1 AND json_extract(data,'$.updatedAt')=?4
             AND json_extract(data,'$.revision') IS ?5)",
            params![
                project,
                RULES,
                required(rule, "id")?,
                required(rule, "updatedAt")?,
                rule["revision"].as_str()
            ],
            |row| row.get(0),
        )?;
        ensure!(current, "Evaluation rule changed or was disabled");
        Ok(())
    }
}

enum AssignmentMode {
    Editing,
    Activating,
    Backfill,
}

pub(crate) fn details(store: &Store, project: &str, id: &str) -> Result<Value> {
    let rule = store
        .resource(project, RULES, id)?
        .filter(|rule| rule["id"] == id && visible(rule))
        .ok_or_else(|| fail("NOT_FOUND", "Rule not found"))?;
    wire(store, project, rule)
}

pub(super) fn visible(rule: &Value) -> bool {
    rule["assignments"].is_array()
}

fn wire(store: &Store, project: &str, mut rule: Value) -> Result<Value> {
    let assignments = rule["assignments"]
        .as_array_mut()
        .context("Rule assignments are invalid")?;
    for assignment in assignments {
        let id = required(assignment, "evaluatorId")?;
        let evaluator = catalog::get(store, project, id)?;
        assignment["evaluator"] = json!({"id":evaluator["id"],"name":evaluator["name"],
            "type":evaluator["type"],"description":evaluator["description"],"latestVersion":evaluator["latestVersion"],
            "blockedAt":evaluator["blockedAt"],"isBuiltIn":evaluator["isBuiltIn"],"usesModel":evaluator["usesModel"],
            "blockReason":evaluator["blockReason"],"blockMessage":evaluator["blockMessage"]});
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

pub(crate) fn browse(
    store: &Store,
    project: &str,
    operation: &str,
    input: &Value,
) -> Result<Value> {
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
            catalog::get(store, project, evaluator)?;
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

pub(crate) fn change(
    store: &Store,
    project: &str,
    operation: &str,
    input: &Value,
) -> Result<Value> {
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
        let mode = if enabled && operation != "detach" { AssignmentMode::Activating } else { AssignmentMode::Editing };
        let assignments = validate_assignments(tx, project, &rule["assignments"], assignments, mode)?;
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
    mode: AssignmentMode,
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
            let already_attached = existing
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["evaluatorId"] == id));
            if !matches!(mode, AssignmentMode::Editing) || !already_attached {
                registry::check(tx, project, &evaluator["definition"])?;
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
            let mut binding = json!({"id":key,"evaluatorId":id,"variableMapping":override_mapping});
            if matches!(mode, AssignmentMode::Backfill) {
                binding["evaluatorVersionId"] = json!(required(version, "id")?);
                binding["evaluatorName"] = evaluator["name"].clone();
            }
            Ok(binding)
        })
        .collect()
}

pub(super) fn set_enabled(rule: &mut Value, was_enabled: bool, enabled: bool) {
    // Two edits, including a disable/re-enable, can share one updatedAt millisecond.
    rule["revision"] = json!(Uuid::new_v4().to_string());
    rule["enabled"] = json!(enabled);
    rule["status"] = json!(if enabled { "ACTIVE" } else { "INACTIVE" });
    if enabled && !was_enabled {
        rule["scanFromNs"] = json!(now_ns());
        rule["scanFromId"] = json!("");
    }
}

pub(crate) fn bulk(store: &Store, project: &str, operation: &str, input: &Value) -> Result<Value> {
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
            if enabled {
                let assignments = rule["assignments"]
                    .as_array()
                    .cloned()
                    .context("Invalid evaluator assignments")?;
                validate_assignments(
                    tx,
                    project,
                    &rule["assignments"],
                    assignments,
                    AssignmentMode::Activating,
                )?;
            }
            let was_enabled = rule["enabled"] == true;
            set_enabled(&mut rule, was_enabled, enabled);
            Store::write_resource(tx, project, RULES, rule)?;
        }
        Ok(json!({"success":true,"count":ids.len()}))
    })
}

pub(crate) fn queue_batch(store: &Store, project: &str, input: &Value) -> Result<Value> {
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
        let assignments = validate_assignments(
            tx,
            project,
            &Value::Null,
            selection,
            AssignmentMode::Backfill,
        )?;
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
