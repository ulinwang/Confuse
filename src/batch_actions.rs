use crate::{shared::fail, shared::query::paginate};
use crate::{shared::required, store::Store};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const EVALUATION_ACTION: &str = "observation-run-batched-evaluation";
pub(crate) const ADD_OBSERVATIONS: &str = "observation-add-to-dataset";
pub(crate) const JOBS: &str = "batch-actions";

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    let actions = rows(store, project)?;
    match name {
        "batchAction.all" => {
            let total = actions.len();
            let mut page = input.clone();
            page["orderBy"] = json!({"column":"createdAt","order":"DESC"});
            Ok(json!({"batchActions":paginate(actions,&page)?,"totalCount":total}))
        }
        "batchAction.byId" => {
            let id = required(input, "batchActionId")?;
            actions
                .into_iter()
                .find(|row| row["id"] == id)
                .ok_or_else(|| fail("NOT_FOUND", "Batch action not found"))
        }
        "table.getIsBatchActionInProgress" => {
            let table = required(input, "tableName")?;
            let action = required(input, "actionId")?;
            Ok(json!(actions.iter().any(|row| (row["tableName"] == table
                || (action == ADD_OBSERVATIONS
                    && matches!(table, "events" | "observations")))
                && row["actionType"] == action
                && matches!(
                    row["status"].as_str(),
                    Some("QUEUED" | "PROCESSING")
                ))))
        }
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn rows(store: &Store, project: &str) -> Result<Vec<Value>> {
    let failures = store.access(|db| {
        let mut query = db.prepare(
            "SELECT json_extract(data,'$.ruleId'), count(DISTINCT json_extract(data,'$.targetId'))
             FROM resources WHERE project=?1 AND kind='evaluation-runs'
             AND json_extract(data,'$.success')=0
             AND json_extract(data,'$.ruleId') IN (
                 SELECT id FROM resources WHERE project=?1 AND kind='evaluation-backfills'
             )
             GROUP BY json_extract(data,'$.ruleId')",
        )?;
        Ok(query
            .query_map([project], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
            })?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?)
    })?;
    let mut rows = store.resources(project, JOBS)?;
    for action in store.resources(project, "evaluation-backfills")? {
        let id = required(&action, "id")?;
        let failed = failures.get(id).copied().unwrap_or_default();
        let targets = action["targets"].as_array().map_or(0, Vec::len);
        let processed = action["processed"].as_u64().unwrap_or(0);
        let stored = action["status"].as_str().unwrap_or("QUEUED");
        let status = match (stored, failed, processed) {
            ("COMPLETED", 0, _) => "COMPLETED",
            ("COMPLETED", _, _) if failed == processed => "FAILED",
            ("COMPLETED", _, _) => "PARTIAL",
            ("QUEUED", _, count) if count > 0 => "PROCESSING",
            _ => stored,
        };
        let finished = (stored == "COMPLETED")
            .then_some(action.get("finishedAt").unwrap_or(&action["updatedAt"]));
        rows.push(
            json!({"id":id,"projectId":project,"actionType":EVALUATION_ACTION,
            "tableName":"events","createdAt":action["createdAt"],"finishedAt":finished,
            "status":status,"totalCount":targets,"processedCount":processed,"failedCount":failed,
            "log":null,"config":{"sampling":action["sampling"]}}),
        );
    }
    for row in &mut rows {
        if let Some(fields) = row.as_object_mut() {
            fields.remove("targets");
        }
        row["userId"] = json!("confuse-local");
        row["user"] = json!({"name":"Local","image":null});
    }
    Ok(rows)
}
