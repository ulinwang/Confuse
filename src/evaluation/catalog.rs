use super::{registry, rules};
use crate::{
    model::parse_time,
    resources::{read_resource, read_resources, string_list},
    shared::query::{includes, paginate, table_page},
    shared::{fail, required},
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

const EVALUATORS: &str = "evaluators";
const VERSIONS: &str = "evaluator-versions";
pub(super) const SETTINGS: &str = "evaluator-settings";
pub(super) const DEFAULT_MODEL: &str = "default-model";

fn actor() -> Value {
    json!({"id":"confuse-local","name":"Local","email":null,"image":null})
}

pub(super) fn visible(row: &Value) -> bool {
    row["latestVersion"].is_object() && row["deletedAt"].is_null()
}

pub(super) fn get(store: &Store, project: &str, id: &str) -> Result<Value> {
    store
        .resource(project, EVALUATORS, id)?
        .filter(|row| row["id"] == id && visible(row))
        .map(|row| availability(store, project, row))
        .ok_or_else(|| fail("NOT_FOUND", "Evaluator not found"))
}

fn availability(store: &Store, project: &str, mut row: Value) -> Value {
    let definition = &row["definition"];
    let uses_model = registry::uses_model(definition);
    if definition["type"] == "PLUGIN"
        && let Some(message) = crate::plugins::blocked(store, project, definition)
    {
        row["blockedAt"] = row["updatedAt"].clone();
        row["blockReason"] = json!("PLUGIN_UNAVAILABLE");
        row["blockMessage"] = json!(message);
    }
    row["usesModel"] = json!(uses_model);
    row
}

fn hydrated(mut row: Value, rules: &[Value], default: &Value) -> Value {
    let assignments = rules.iter().flat_map(|rule| {
        rule["assignments"].as_array().into_iter().flatten()
            .filter(|assignment| assignment["evaluatorId"] == row["id"]).map(|assignment| json!({
                "id":assignment["id"], "evaluationRuleId":rule["id"],
                "variableMapping":assignment["variableMapping"],
                "evaluationRule":{"id":rule["id"],"name":rule["name"],"status":rule["status"],
                    "targetObject":rule["targetObject"],"filter":rule["filter"],"enabled":rule["enabled"]},
            }))
    }).collect::<Vec<_>>();
    let active = assignments
        .iter()
        .any(|assignment| assignment["evaluationRule"]["status"] == "ACTIVE");
    row["assignedRuleIds"] = json!(
        assignments
            .iter()
            .map(|item| &item["evaluationRuleId"])
            .collect::<Vec<_>>()
    );
    row["hasActiveRules"] = json!(active);
    row["_count"] = json!({"assignments":assignments.len()});
    row["assignments"] = json!(assignments);
    row["status"] = json!(if !row["blockedAt"].is_null() {
        "BLOCKED"
    } else if active {
        "ACTIVE"
    } else {
        "INACTIVE"
    });
    row["createdByUser"] = actor();
    row["creator"] = json!("Local");
    row["versions"] = json!([row["latestVersion"]]);
    row["effectiveModel"] = if row["type"] == "PLUGIN" {
        row["latestVersion"]["model"].clone()
    } else {
        row["latestVersion"]["model"]
            .as_str()
            .map_or_else(|| default["model"].clone(), |model| json!(model))
    };
    row["model"] = row["effectiveModel"].clone();
    row
}

pub(crate) fn details(store: &Store, project: &str, id: &str) -> Result<Value> {
    let evaluator = get(store, project, id)?;
    let default = store
        .resource(project, SETTINGS, DEFAULT_MODEL)?
        .unwrap_or_default();
    let rules = store.resources(project, "evaluation-rules")?;
    let mut data = hydrated(evaluator, &rules, &default);
    if let Some(rule) = rules.iter().find(|rule| {
        rule["targetObject"] == "event"
            && rule["assignments"]
                .as_array()
                .is_some_and(|list| list.iter().any(|item| item["evaluatorId"] == id))
    }) {
        data["sampleFilter"] = rule["filter"].clone();
    }
    Ok(data)
}

fn matching(row: &Value, input: &Value) -> bool {
    let search = input["search"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    row["name"]
        .as_str()
        .is_some_and(|name| name.to_lowercase().contains(&search))
        && includes(row, &input["filter"])
}

pub(crate) enum View {
    Table,
    Gallery,
    Filters,
    Options,
}

pub(crate) fn browse(store: &Store, project: &str, view: View, input: &Value) -> Result<Value> {
    let rules = store.resources(project, "evaluation-rules")?;
    let default = store
        .resource(project, SETTINGS, DEFAULT_MODEL)?
        .unwrap_or_default();
    let mut rows = store
        .resources(project, EVALUATORS)?
        .into_iter()
        .filter(visible)
        .map(|row| hydrated(availability(store, project, row), &rules, &default))
        .filter(|row| matching(row, input))
        .collect::<Vec<_>>();
    let total = rows.len();
    let limit = limit(input)?;
    match view {
        View::Options => {
            rows.sort_by(|a, b| {
                a["name"]
                    .as_str()
                    .cmp(&b["name"].as_str())
                    .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
            });
            rows.truncate(limit);
            Ok(json!(rows))
        }
        View::Filters => {
            let options = |field: &str| {
                rows.iter()
                    .filter_map(|row| row[field].as_str())
                    .collect::<BTreeSet<_>>()
            };
            Ok(
                json!({"name":options("name"),"creator":options("creator"),"model":options("effectiveModel")}),
            )
        }
        View::Gallery => {
            let key = |row: &Value| {
                (
                    parse_time(&row["createdAt"]).unwrap_or_default(),
                    row["id"].as_str().unwrap_or_default().to_owned(),
                )
            };
            rows.sort_by_key(|row| std::cmp::Reverse(key(row)));
            if input["cursor"].is_object() {
                let cursor = key(&input["cursor"]);
                rows.retain(|row| key(row) < cursor);
            }
            let next = (rows.len() > limit)
                .then(|| json!({"id":rows[limit-1]["id"],"createdAt":rows[limit-1]["createdAt"]}));
            rows.truncate(limit);
            Ok(json!({"evaluators":rows,"totalItems":total,"nextCursor":next}))
        }
        View::Table => {
            let mut page = table_page(input);
            if page["orderBy"].is_null() {
                page["orderBy"] = json!({"column":"updatedAt","order":"DESC"});
            }
            Ok(json!({"evaluators":paginate(rows,&page)?,"totalItems":total}))
        }
    }
}

fn limit(input: &Value) -> Result<usize> {
    let limit = input["limit"].as_u64().unwrap_or(50);
    if !(1..=500).contains(&limit) {
        bail!("Invalid pagination limit");
    }
    Ok(limit as usize)
}

pub(crate) fn versions(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let id = required(input, "evaluatorId")?;
    get(store, project, id)?;
    let limit = limit(input)?;
    let until = input["cursor"]
        .as_str()
        .map(|cursor| -> Result<_> {
            let token: Value = serde_json::from_slice(
                &URL_SAFE_NO_PAD
                    .decode(cursor)
                    .context("Invalid version cursor")?,
            )?;
            token["version"]
                .as_u64()
                .filter(|n| *n > 0 && token["v"] == 1)
                .context("Invalid version cursor")
        })
        .transpose()?
        .unwrap_or(u64::MAX);
    let mut data = store.access(|conn| {
        let mut query = conn.prepare("SELECT data FROM resources
            WHERE project=?1 AND kind=?2 AND json_extract(data,'$.evaluatorId')=?3
            AND json_extract(data,'$.version') < ?4 ORDER BY json_extract(data,'$.version') DESC LIMIT ?5")?;
        query.query_map(params![project, VERSIONS,id, i64::try_from(until).unwrap_or(i64::MAX),limit as i64 + 1], |row| row.get::<_, String>(0))?
            .map(|row| decode::<Value>(&row?)).collect::<Result<Vec<_>>>()
    })?;
    let next = (data.len() > limit).then(|| {
        URL_SAFE_NO_PAD.encode(json!({"v":1,"version":data[limit-1]["version"]}).to_string())
    });
    data.truncate(limit);
    Ok(json!({"data":data,"nextCursor":next}))
}

pub(super) fn exact(tx: &Transaction<'_>, project: &str, id: &str) -> Result<Option<Value>> {
    let result: Option<String> = tx
        .query_row(
            "SELECT data FROM resources WHERE project=?1 AND kind=?2 AND id=?3",
            params![project, EVALUATORS, id],
            |row| row.get(0),
        )
        .optional()?;
    result.as_deref().map(decode::<Value>).transpose()
}

pub(super) fn for_assignment(
    tx: &Transaction<'_>,
    project: &str,
    assignment: &Value,
) -> Result<Option<Value>> {
    let id = required(assignment, "evaluatorId")?;
    // Live rules and jobs from before version pinning use the current evaluator.
    if assignment.get("evaluatorVersionId").is_none() {
        return Ok(exact(tx, project, id)?.filter(visible));
    }
    let version = required(assignment, "evaluatorVersionId")?;
    Ok(read_resource(tx, project, VERSIONS, version)?
        .filter(|row| row["id"] == version && row["evaluatorId"] == id)
        .map(|definition| {
            json!({
                "name":assignment["evaluatorName"],
                "definition":definition,
                "latestVersion":{"id":version}
            })
        }))
}

pub(crate) fn save(store: &Store, project: &str, input: &Value, edit: bool) -> Result<String> {
    let name = required(input, "name")?.trim();
    let description = input["description"].as_str().map(str::trim);
    if name.is_empty()
        || name.chars().count() > 500
        || description.is_some_and(|text| text.chars().count() > 2000)
    {
        bail!("Invalid evaluator name or description");
    }
    let id = input["evaluatorId"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    if !edit && Uuid::parse_str(&id).is_err() {
        bail!("Invalid evaluator ID");
    }
    let definition = registry::normalize(store, project, &input["definition"])?;
    if definition["type"] == "LLM_AS_JUDGE"
        && let Some(provider) = definition["provider"].as_str()
    {
        store.provider(project, provider)?;
    }
    store.transaction(|tx| {
        registry::check(tx, project, &definition)?;
        let prev = exact(tx, project, &id)?;
        let old = prev.as_ref().filter(|row| visible(row));
        if edit && old.is_none() {
            return Err(fail("NOT_FOUND", "Evaluator not found"));
        }
        if old.is_some_and(|existing| {
            existing["type"] != definition["type"]
                && (existing["type"] == "PLUGIN" || definition["type"] == "PLUGIN")
        }) {
            bail!("Create a separate evaluator to change its execution type");
        }
        let unchanged = old.is_some_and(|row| row["definition"] == definition);
        if !edit && prev.is_some() {
            if unchanged && old.is_some_and(|row| row["name"] == name && row["description"] == json!(description)) {
                return Ok(id);
            }
            return Err(fail("CONFLICT", "An evaluator with this ID already exists"));
        }
        let version = if unchanged {
            old.context("Missing evaluator")?["latestVersion"].clone()
        } else {
            let next = old.and_then(|row| row["latestVersion"]["version"].as_u64()).unwrap_or(0) + 1;
            let mut version = definition.clone();
            version["evaluatorId"] = json!(id);
            version["version"] = json!(next);
            version["evaluator"] = json!({"type":definition["type"]});
            version["createdByUser"] = actor();
            Store::write_resource(tx, project, VERSIONS, version)?
        };
        Store::write_resource(tx, project, EVALUATORS, json!({"id":id,"name":name,
            "type":definition["type"],"description":description,"definition":definition,"latestVersion":version,
            "isBuiltIn":false,"blockedAt":null,"blockReason":null,"blockMessage":null,
            "createdByUserId":"confuse-local"}))?;
        Ok(id)
    })
}

pub(crate) fn delete(store: &Store, project: &str, input: &Value) -> Result<Value> {
    let ids = if input["isBatchAction"] == true {
        let rules = store.resources(project, rules::RULES)?;
        let default = store
            .resource(project, SETTINGS, DEFAULT_MODEL)?
            .unwrap_or_default();
        store
            .resources(project, EVALUATORS)?
            .into_iter()
            .filter(visible)
            .map(|row| hydrated(availability(store, project, row), &rules, &default))
            .filter(|row| matching(row, input))
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect()
    } else if let Some(id) = input["evaluatorId"].as_str() {
        vec![id.to_owned()]
    } else {
        let ids = string_list(&input["evaluatorIds"]);
        if ids.is_empty() || ids.len() > 100 {
            bail!("Choose up to 100 evaluators");
        }
        ids
    };
    let ids = ids.iter().map(String::as_str).collect::<BTreeSet<_>>();
    store.transaction(|tx| {
        for id in &ids {
            let exists = exact(tx, project, id)?.is_some_and(|row| visible(&row));
            if !exists {
                return Err(fail("NOT_FOUND", "Evaluator not found"));
            }
            tx.execute(
                "DELETE FROM resources WHERE project=?1 AND
                ((kind=?2 AND id=?3) OR (kind=?4 AND json_extract(data,'$.evaluatorId')=?3))",
                params![project, EVALUATORS, id, VERSIONS],
            )?;
        }
        // Re-read in the deletion transaction to preserve concurrent rule edits.
        for mut rule in read_resources(tx, project, rules::RULES)? {
            if let Some(assignments) = rule["assignments"].as_array_mut() {
                let before = assignments.len();
                assignments.retain(|item| {
                    item["evaluatorId"]
                        .as_str()
                        .is_none_or(|id| !ids.contains(id))
                });
                if assignments.len() != before {
                    let empty = assignments.is_empty();
                    let enabled = rule["enabled"] == true;
                    rules::set_enabled(&mut rule, enabled, enabled && !empty);
                    Store::write_resource(tx, project, rules::RULES, rule)?;
                }
            }
        }
        Ok(json!({"success":true}))
    })
}
