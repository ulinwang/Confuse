use crate::{
    comments::{lookup_object_id, resolve_object_id},
    shared::fail,
    shared::query::paginate,
};
use crate::{
    model::{iso, now_ns, parse_time},
    resources::string_list,
    shared::required,
    store::{Store, decode},
};
use anyhow::{Context, Result, bail};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

const QUEUES: &str = "annotation-queues";
const ITEMS: &str = "annotation-items";

pub(crate) fn request(store: &Store, project: &str, name: &str, input: &Value) -> Result<Value> {
    match name {
        "annotationQueues.hasAny"
        | "annotationQueues.count"
        | "annotationQueues.allNamesAndIds" => {
            let rows = store.resources(project, QUEUES)?;
            Ok(match name {
                "annotationQueues.hasAny" => json!(!rows.is_empty()),
                "annotationQueues.count" => json!(rows.len()),
                _ => json!(
                    rows.into_iter()
                        .map(|row| json!({"id":row["id"],"name":row["name"]}))
                        .collect::<Vec<_>>()
                ),
            })
        }
        "annotationQueues.all" | "annotationQueues.byObjectId" => {
            let rows = store.resources(project, QUEUES)?;
            let items: Vec<_> = store
                .resources(project, ITEMS)?
                .into_iter()
                .map(item_defaults)
                .collect();
            if name == "annotationQueues.byObjectId" {
                let object_type = required(input, "objectType")?;
                let requested_id = required(input, "objectId")?;
                let id = lookup_object_id(store, project, object_type, requested_id)?;
                let mut total = 0;
                let mapped = rows
                    .into_iter()
                    .map(|row| {
                        let mut entries = items.iter().filter(|item| {
                            item["queueId"] == row["id"]
                                && item["objectType"] == object_type
                                && (item["objectId"] == id.as_ref()
                                    || item["objectId"] == requested_id)
                        });
                        let mut result = json!({"id":row["id"],"name":row["name"]});
                        if let Some(item) = entries.next() {
                            result["itemId"] = item["id"].clone();
                            result["status"] = item["status"].clone();
                            total += 1 + entries.count();
                        }
                        result
                    })
                    .collect::<Vec<_>>();
                return Ok(json!({"queues":mapped,"totalCount":total}));
            }
            let count = rows.len();
            let configurations = store.resources(project, "score-configs")?;
            let queues = paginate(rows, input)?
                .into_iter()
                .map(|mut row| {
                    let in_queue = || items.iter().filter(|item| item["queueId"] == row["id"]);
                    let completed = in_queue()
                        .filter(|item| item["status"] == "COMPLETED")
                        .count();
                    let pending = in_queue()
                        .filter(|item| item["status"] != "COMPLETED")
                        .count();
                    attach_score_configs(&mut row, &configurations);
                    row["countCompletedItems"] = json!(completed);
                    row["countPendingItems"] = json!(pending);
                    row["isCurrentUserAssigned"] = json!(true);
                    row
                })
                .collect::<Vec<_>>();
            Ok(json!({"totalCount":count,"queues":queues}))
        }
        "annotationQueues.byId" => {
            let id = required(input, "queueId")?;
            let mut row = find(store, project, QUEUES, id)?;
            attach_score_configs(&mut row, &store.resources(project, "score-configs")?);
            if let Some(id) = row["sessionViewId"].as_str() {
                row["sessionViewConfig"] =
                    crate::observability::session_views::queue_config(store, project, id)?;
            }
            Ok(row)
        }
        "annotationQueues.create" | "annotationQueues.update" => {
            let current = if name == "annotationQueues.update" {
                Some(find(store, project, QUEUES, required(input, "queueId")?)?)
            } else {
                None
            };
            let mut row = current.unwrap_or_else(
                || json!({"description":null,"sessionViewId":null,"sessionViewConfig":null}),
            );
            for field in ["name", "description", "scoreConfigIds", "sessionViewId"] {
                if let Some(value) = input.get(field) {
                    row[field] = value.clone();
                }
            }
            let label = required(&row, "name")?.trim();
            if label.is_empty()
                || label.chars().count() > 35
                || label.contains(['<', '>', '\0'])
                || row["description"].as_str().is_some_and(|text| {
                    text.chars().count() > 1000 || text.contains(['<', '>', '\0'])
                })
            {
                bail!("Invalid annotation queue name or description");
            }
            let ids = string_list(&row["scoreConfigIds"]);
            let available = store.resources(project, "score-configs")?;
            if ids.is_empty()
                || ids.len() > 100
                || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
                || ids
                    .iter()
                    .any(|id| !available.iter().any(|config| config["id"] == id.as_str()))
            {
                bail!("Select at least one available score configuration");
            }
            row["name"] = json!(label);
            if let Some(id) = row["sessionViewId"].as_str() {
                row["sessionViewConfig"] =
                    crate::observability::session_views::queue_config(store, project, id)?;
            } else {
                row["sessionViewConfig"] = Value::Null;
            }
            store.transaction(|tx| {
                let collision = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM resources WHERE project=?1 AND kind='annotation-queues'
                      AND name=?2 AND id<>?3)",
                    params![project,row["name"].as_str(),row["id"].as_str().unwrap_or_default()], |r|r.get::<_,bool>(0)
                )?;
                if collision {
                    return Err(fail("CONFLICT","An annotation queue with this name already exists"));
                }
                Store::write_resource(tx,project,QUEUES,row)
            })
        }
        "annotationQueues.delete" => {
            let id = required(input, "queueId")?;
            let row = find(store, project, QUEUES, id)?;
            store.transaction(|tx| {
                if tx.execute("DELETE FROM resources WHERE project=?1 AND kind='annotation-queues' AND id=?2",params![project,id])? == 0 {
                    return Err(fail("NOT_FOUND","Annotation queue not found"));
                }
                tx.execute("DELETE FROM resources WHERE project=?1 AND kind='annotation-items' AND json_extract(data,'$.queueId')=?2",params![project,id])?;
                Ok(row)
            })
        }
        "annotationQueues.fetchAndLockNext" => {
            let id = required(input, "queueId")?;
            let seen = string_list(&input["seenItemIds"]);
            let now = now_ns();
            let row = store.transaction(|tx| {
                let mut select = tx.prepare("SELECT data FROM resources WHERE project=?1 AND kind='annotation-items'
                    AND json_extract(data,'$.queueId')=?2 AND json_extract(data,'$.status')='PENDING' ORDER BY created_ns,id")?;
                for data in select.query_map(params![project,id],|r|r.get::<_,String>(0))? {
                    let mut row: Value = decode(&data?)?;
                    if seen.iter().any(|id|row["id"]==id.as_str())
                        || (row["lockedByUserId"]!="confuse-local" &&
                            parse_time(&row["lockedAt"]).is_some_and(|at| at > now - 300_000_000_000))
                    {
                        continue;
                    }
                    row["lockedAt"] = json!(iso(now));
                    row["lockedByUserId"] = json!("confuse-local");
                    return Store::write_resource(tx,project,ITEMS,row);
                }
                Ok(Value::Null)
            })?;
            inflate_item(store, project, row)
        }
        "annotationQueueItems.itemsByQueueId"
        | "annotationQueueItems.unseenPendingItemCountByQueueId" => {
            let queue = required(input, "queueId")?;
            let mut items = store.resources(project, ITEMS)?;
            items.iter_mut().for_each(|row| {
                *row = item_defaults(std::mem::take(row));
            });
            items.retain(|row| row["queueId"] == queue);
            if name.ends_with("unseenPendingItemCountByQueueId") {
                let seen = string_list(&input["seenItemIds"]);
                return Ok(json!(
                    items
                        .iter()
                        .filter(|row| row["status"] == "PENDING"
                            && !seen.iter().any(|id| row["id"] == id.as_str()))
                        .count()
                ));
            }
            let total = items.len();
            let rows = paginate(items, input)?
                .into_iter()
                .map(|row| inflate_item(store, project, row))
                .collect::<Result<Vec<_>>>()?;
            Ok(json!({"queueItems":rows,"totalItems":total}))
        }
        "annotationQueueItems.byId" | "annotationQueueItems.typeById" => {
            let id = required(input, "itemId")?;
            let row = store
                .resource(project, ITEMS, id)?
                .filter(|row| row["id"] == id)
                .map(item_defaults)
                .unwrap_or(Value::Null);
            if name.ends_with("typeById") {
                return Ok(if row["queueId"] == input["queueId"] {
                    row["objectType"].clone()
                } else {
                    Value::Null
                });
            }
            inflate_item(store, project, row)
        }
        "annotationQueueItems.createMany" => {
            let queue = find(store, project, QUEUES, required(input, "queueId")?)?;
            let kind = required(input, "objectType")?;
            let ids = string_list(&input["objectIds"]);
            if !matches!(kind, "TRACE" | "OBSERVATION" | "SESSION")
                || ids.is_empty()
                || ids.len() > 1000
                || input["isBatchAction"] == true
            {
                bail!("Select 1 to 1000 items to add to the annotation queue");
            }
            let resolved = ids
                .iter()
                .map(|id| {
                    resolve_object_id(store, project, kind, id)?
                        .ok_or_else(|| fail("NOT_FOUND", "Annotation target not found"))
                })
                .collect::<Result<Vec<_>>>()?;
            let count = resolved.len();
            store.transaction(|tx| {
                for id in resolved {
                    Store::write_resource(tx,project,ITEMS,json!({
                        "queueId":queue["id"],"objectType":kind,"objectId":id,"status":"PENDING",
                        "completedAt":null,"annotatorUserId":null,"lockedAt":null,"lockedByUserId":null,
                    }))?;
                }
                Ok(())
            })?;
            Ok(json!({"createdCount":count,"queueName":queue["name"],"queueId":queue["id"]}))
        }
        "annotationQueueItems.complete" => {
            let id = required(input, "itemId")?;
            store.transaction(|tx| {
                let data: Option<String> = tx.query_row(
                    "SELECT data FROM resources WHERE project=?1 AND kind='annotation-items' AND id=?2",
                    params![project,id],|row|row.get(0),
                ).optional()?;
                let mut row: Value = decode(data.as_deref().ok_or_else(||fail("NOT_FOUND","Annotation item not found"))?)?;
                if row["status"] == "COMPLETED" {
                    return Ok(row);
                }
                row["status"]=json!("COMPLETED");
                row["completedAt"]=json!(iso(now_ns()));
                row["annotatorUserId"]=json!("confuse-local");
                Store::write_resource(tx,project,ITEMS,row)
            })
        }
        "annotationQueueItems.deleteMany" => {
            let ids = string_list(&input["itemIds"]);
            if ids.is_empty() || ids.len() > 1000 {
                bail!("Select 1 to 1000 annotation items");
            }
            store.transaction(|tx| {
                let mut removed = 0;
                for id in ids {
                    removed += tx.execute("DELETE FROM resources WHERE project=?1 AND kind='annotation-items' AND id=?2",params![project,id])?;
                }
                Ok(json!({"deletedCount":removed}))
            })
        }
        _ => Err(fail(
            "NOT_IMPLEMENTED",
            format!("Workspace procedure is unavailable: {name}"),
        )),
    }
}

fn find(store: &Store, project: &str, kind: &str, id: &str) -> Result<Value> {
    store
        .resource(project, kind, id)?
        .filter(|row| row["id"] == id)
        .ok_or_else(|| fail("NOT_FOUND", "Annotation resource not found"))
}

fn attach_score_configs(row: &mut Value, configs: &[Value]) {
    let ids = string_list(&row["scoreConfigIds"]);
    row["scoreConfigs"] = json!(
        ids.iter()
            .filter_map(|id| configs.iter().find(|config| config["id"] == id.as_str()))
            .collect::<Vec<_>>()
    );
}

fn inflate_item(store: &Store, project: &str, mut row: Value) -> Result<Value> {
    if row.is_null() {
        return Ok(row);
    }
    row = item_defaults(row);
    row["lockedByUser"] = if row["lockedByUserId"] == "confuse-local" {
        json!({"name":"Local"})
    } else {
        Value::Null
    };
    row["annotatorUserName"] = if row["annotatorUserId"] == "confuse-local" {
        json!("Local")
    } else {
        Value::Null
    };
    row["annotatorUserImage"] = Value::Null;
    if row["objectType"] == "OBSERVATION" {
        let id = row["objectId"]
            .as_str()
            .context("Missing annotation target")?;
        row["parentTraceId"] = json!(
            store
                .observation(project, id)?
                .map(|observation| observation.trace_id)
        );
    }
    Ok(row)
}

fn item_defaults(mut row: Value) -> Value {
    if row["objectId"].is_null() && row["traceId"].is_string() {
        row["objectId"] = row["traceId"].clone();
        row["objectType"] = json!("TRACE");
    }
    row
}
